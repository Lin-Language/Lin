use super::*;

// -------------------------------------------------------------------------
// Null/union elision helpers (CK.2)
// -------------------------------------------------------------------------

/// The one numeric type every position of a fixed-length array has, if they all have the same one.
fn uniform_flat_scalar(positions: &[Type]) -> Option<Type> {
    let first = positions.first().filter(|t| t.is_flat_scalar())?;
    positions.iter().all(|t| t == first).then(|| first.clone())
}

/// True iff `ty` is fully concrete — no `TypeVar` or `Named` anywhere in its tree.
/// Used as a safety guard before calling `is_compatible` as a definite-subtype check:
/// `is_compatible` is permissive for `Named` targets (returns `true` when the env is
/// unavailable, which lin-ir lowering doesn't have), so we only elide when BOTH sides
/// are fully resolved.
fn type_is_concrete(ty: &Type) -> bool {
    match ty {
        Type::TypeVar(_) | Type::Named(_) => false,
        Type::Union(vs) => vs.iter().all(type_is_concrete),
        Type::Array(inner) | Type::Iterator(inner) | Type::Stream(inner)
        | Type::Promise(inner) | Type::Shared(inner) => type_is_concrete(inner),
        Type::Opaque(_, args) => args.iter().all(type_is_concrete),
        Type::FixedArray(elems) => elems.iter().all(type_is_concrete),
        Type::Map { key, value, .. } => type_is_concrete(key) && type_is_concrete(value),
        Type::Object { fields, .. } => fields.values().all(type_is_concrete),
        Type::Function { params, ret, .. } => {
            params.iter().all(type_is_concrete) && type_is_concrete(ret)
        }
        _ => true,
    }
}

/// True iff every possible runtime value of type `val` is guaranteed to satisfy an
/// `is check_ty` test at runtime. The runtime `is` is a TAG check (`lin_get_tag`), so this
/// must mirror tag identity — NOT assignment-compatibility. In particular numeric *widening*
/// (`Int32` is assignable to `Int64`/`Float64`) must NOT count: an `Int32` value carries
/// `TAG_INT32`, so `(x: Int32) is Int64` is FALSE at runtime. Using `is_compatible` here was
/// unsound — it elided cross-numeric `is` to `true`. We instead require exact tag identity
/// (with union expansion), which is what the runtime tag check enforces.
///
/// Conservative: returns `false` whenever the proof cannot be established by exact match, so we
/// NEVER incorrectly elide a check that could genuinely be false at runtime.
pub(crate) fn is_definitely_subtype(val: &Type, check_ty: &Type) -> bool {
    if !type_is_concrete(val) || !type_is_concrete(check_ty) {
        return false;
    }
    definitely_is_tag(val, check_ty)
}

/// Exact-tag definite-`is`: every runtime tag `val` can present is accepted by `is check_ty`.
/// A union `val` must have ALL members match; a union `check_ty` is satisfied when some member is
/// the exact `val` type. Only exact `Type` equality counts (no numeric/structural widening) —
/// that is precisely what the runtime `lin_get_tag` comparison enforces.
fn definitely_is_tag(val: &Type, check_ty: &Type) -> bool {
    match val {
        Type::Union(vs) => vs.iter().all(|v| definitely_is_tag(v, check_ty)),
        _ => match check_ty {
            Type::Union(cs) => cs.iter().any(|c| c == val),
            _ => check_ty == val,
        },
    }
}

/// PERFORMANCE.md § Nullable sums: own a `S | Null` slot value read at a narrower / wider type (`d` is the `Coerce` of the
/// slot temp). A real conversion (a variant record projection, a sub-union re-projection, a boxed
/// value projected into `S | Null`) yields a FRESH +1: register it. A same-pointer re-typing (`S`,
/// `S | Null` with the same tags) aliases the slot: retain it so the read owns its own reference.
/// `Null` carries nothing.
/// #163: a `*SumNode` slot (an eligible sum `S`) read at a narrower UNION whose physical
/// representation differs — a match `else` arm's residual sub-union. A sub-union of a non-recursive
/// sum is a sum with its own positional tag layout; a sub-union of a RECURSIVE sum is a boxed union
/// (its `Named` children name the full sum, PERFORMANCE.md § Nullable sums). Without a conversion at the read, the
/// raw node flows on under the sub-union's static type, and every consumer that does not itself
/// re-project — a match/if merge, an array push, a map store — mis-reads it (wrong variant, or a
/// node read as a `TaggedVal*`). The read is a Coerce into the narrowed type: a fresh +1 projection
/// (or materialized box), registered owned.
pub(crate) fn sum_read_narrowed(stored: &Type, want: &Type) -> bool {
    crate::repr::sum_type_eligible(stored) && matches!(want, Type::Union(_)) && type_repr_differs(stored, want)
}

/// `Some(a')` — `a` re-typed at its slot's STORED sum type — when `a` is a local read of a
/// `*SumNode` slot narrowed to a sub-union (`sum_read_narrowed`). Consumers that accept the full
/// sum's node as is (a call param of that sum, a match scrutinee) use it to skip the conversion
/// into the sub-union: the runtime value is the same node either way (#163).
pub(crate) fn widen_narrowed_sum_local(a: &TypedExpr, builder: &FuncBuilder) -> Option<TypedExpr> {
    let TypedExpr::LocalGet { slot, ty, .. } = a else { return None };
    let stored = builder.temp_types.get(builder.slots.get(slot)?)?;
    if !sum_read_narrowed(stored, ty) {
        return None;
    }
    let mut w = a.clone();
    if let TypedExpr::LocalGet { ty, .. } = &mut w {
        *ty = stored.clone();
    }
    Some(w)
}

/// `Some(a')` — `a` re-typed at its slot's STORED sum type — when `a` is a local read of a `*SumNode`
/// slot narrowed to ONE variant record of that sum (an `is V` arm). A consumer that takes the whole
/// sum's node as is (a call param of the sum or `S | Null`) reuses the node instead of converting it
/// into the variant record and back, which a variant with nullable sum children cannot do at all
/// (it has no sealed layout).
pub(crate) fn widen_narrowed_variant_local(a: &TypedExpr, builder: &FuncBuilder) -> Option<TypedExpr> {
    let TypedExpr::LocalGet { slot, ty, .. } = a else { return None };
    let stored = builder.temp_types.get(builder.slots.get(slot)?)?;
    if !crate::repr::sum_type_eligible(stored) {
        return None;
    }
    let key = crate::repr::sum_type_discriminant_of(stored)?;
    let (Type::Object { fields, .. }, Type::Union(variants)) = (ty, stored) else { return None };
    let Some(Type::StrLit(d)) = fields.get(&key) else { return None };
    let is_variant = variants.iter().any(|v| {
        matches!(v, Type::Object { fields: vf, .. } if matches!(vf.get(&key), Some(Type::StrLit(x)) if x == d))
    });
    if !is_variant {
        return None;
    }
    let mut w = a.clone();
    if let TypedExpr::LocalGet { ty, .. } = &mut w {
        *ty = stored.clone();
    }
    Some(w)
}

/// ADR-010: a raw `String` / `Int32` slot read at a literal union it was flow-narrowed to
/// (`if c is StopId then c` with `c: String` and `StopId = "r" | "o"`). A literal union is a boxed
/// union while its base type is unboxed, so the narrowed read must box (`Box` in the conversion
/// table). Only literal unions (optionally with `Null`) qualify, so no other read changes.
pub(crate) fn literal_union_narrowing(stored: &Type, want: &Type) -> bool {
    let Type::Union(ms) = want else { return false };
    let base_ok = |m: &Type| match m {
        Type::StrLit(_) => matches!(stored, Type::Str | Type::StrLit(_)),
        Type::IntLit(_) => matches!(stored, Type::Int32 | Type::IntLit(_)),
        Type::Null => true,
        _ => false,
    };
    ms.iter().any(|m| matches!(m, Type::StrLit(_) | Type::IntLit(_)))
        && ms.iter().all(base_ok)
        && is_union_ty(want)
        && type_repr_differs(stored, want)
}

/// Box the narrowed read (see `literal_union_narrowing`). A string box aliases its payload and
/// takes over the payload's reference, so the read first takes its own reference to the string
/// (the slot keeps its own), which the box then owns; the box is registered owned for scope-exit
/// release. Same shape as binding a `String` into a `String | Null` slot. A boxed `Int32` is a
/// fresh shell too (only small integers come from the immortal cache), so the box is registered
/// owned for a scalar source as well, or every narrowed read of a large integer leaks its shell.
pub(crate) fn box_literal_narrowed_read(t: Temp, stored: &Type, want: &Type, builder: &mut FuncBuilder) -> Temp {
    let d = builder.alloc_temp(want.clone());
    builder.emit(Instruction::Coerce { dst: d, src: t, from_ty: stored.clone(), to_ty: want.clone() });
    d
}

/// The receiver expression and its physical sum type for an un-narrowed sum field read
/// (`try_lower_sum_field_read`), or `None` when the receiver is not physically a `*SumNode`.
/// A local narrowed to a sub-union, or a top-level `val` narrowed to a variant inside a closure,
/// is read at its STORED sum type (the same node; no conversion).
fn sum_field_read_receiver(object: &TypedExpr, builder: &FuncBuilder, ctx: &LowerCtx) -> Option<TypedExpr> {
    let sumish = |t: &Type| crate::repr::sum_type_eligible(t) || is_nullable_sum(t);
    let obj_ty = object.ty();
    if let Some(w) = widen_narrowed_sum_local(object, builder) {
        return Some(w);
    }
    if sumish(&obj_ty) {
        return Some(object.clone());
    }
    // A narrowed variant (or sub-union) read of a top-level immutable `val` from inside a closure:
    // `GlobalValGet` loads the stored sum node itself.
    if let TypedExpr::LocalGet { slot, .. } = object {
        if !builder.slots.contains_key(slot)
            && !builder.cell_slots.contains_key(slot)
            && !ctx.global_var_slots.contains(slot)
        {
            if let Some(gty) = ctx.global_val_slots.get(slot) {
                if sumish(gty) {
                    let mut w = object.clone();
                    if let TypedExpr::LocalGet { ty, .. } = &mut w {
                        *ty = gty.clone();
                    }
                    return Some(w);
                }
            }
        }
    }
    None
}

/// True when `try_lower_sum_field_read` serves `object["name"]` (non-emitting twin): the receiver
/// is physically a sum node and some variant carries `name` as a payload field.
pub(crate) fn sum_field_read_applies(object: &TypedExpr, name: &str, builder: &FuncBuilder, ctx: &LowerCtx) -> bool {
    let Some(recv) = sum_field_read_receiver(object, builder, ctx) else { return false };
    let recv_ty = recv.ty();
    let Some(sum_ty) = crate::repr::nullable_sum(&recv_ty).or_else(|| {
        crate::repr::sum_type_eligible(&recv_ty).then(|| recv_ty.clone())
    }) else {
        return false;
    };
    let Some(disc_key) = crate::repr::sum_type_discriminant_of(&sum_ty) else { return false };
    if name == disc_key {
        return false;
    }
    matches!(&sum_ty, Type::Union(vs) if vs.iter().any(|v| matches!(v, Type::Object { fields, .. } if fields.contains_key(name))))
}

/// Reads the discriminant field of a `*SumNode` receiver (`r["type"]` on an un-narrowed sum) as the string
/// literal of the variant its tag names, so no node is materialised. Not for nullable receivers.
pub(crate) fn try_lower_sum_disc_read(
    object: &TypedExpr,
    name: &str,
    result_type: &Type,
    builder: &mut FuncBuilder,
    ctx: &mut LowerCtx,
) -> Option<Temp> {
    let recv = sum_field_read_receiver(object, builder, ctx)?;
    let recv_ty = recv.ty();
    if is_nullable_sum(&recv_ty) || !crate::repr::sum_type_eligible(&recv_ty) {
        return None;
    }
    let sum_ty = Type::sum_canon(&recv_ty);
    let disc_key = crate::repr::sum_type_discriminant_of(&sum_ty)?;
    if disc_key != name {
        return None;
    }
    let Type::Union(variants) = &sum_ty else { return None };
    let discs: Option<Vec<String>> = variants
        .iter()
        .map(|v| match v {
            Type::Object { fields, .. } => match fields.get(&disc_key) {
                Some(Type::StrLit(d)) => Some(d.clone()),
                _ => None,
            },
            _ => None,
        })
        .collect();
    let discs = discs.filter(|d| d.len() >= 2)?;

    let recv_t = lower_expr(&recv, builder, ctx);
    let phys = builder.temp_types.get(&recv_t).cloned().unwrap_or_else(|| recv_ty.clone());
    let node = if crate::repr::sum_type_eligible(&phys) {
        recv_t
    } else {
        let d = builder.alloc_temp(recv_ty.clone());
        builder.emit(Instruction::Coerce { dst: d, src: recv_t, from_ty: phys, to_ty: recv_ty.clone() });
        d
    };
    let result_dst = builder.alloc_temp(result_type.clone());
    let merge_bb = builder.alloc_block("sfd_merge");
    let mut incomings: Vec<(Temp, BlockId)> = Vec::new();
    let n = discs.len();
    for (i, disc) in discs.iter().enumerate() {
        let next_bb = if i + 1 == n {
            None
        } else {
            let cond = builder.alloc_temp(Type::Bool);
            builder.emit(Instruction::SumTagEq { dst: cond, val: node, sum_ty: sum_ty.clone(), disc_value: disc.clone() });
            let hit_bb = builder.alloc_block("sfd_hit");
            let next = builder.alloc_block("sfd_next");
            builder.terminate(Terminator::CondJump { cond, then_block: hit_bb, else_block: next });
            builder.switch_to(hit_bb);
            Some(next)
        };
        let c = builder.const_temp(Const::Str(disc.clone()));
        let out = coerce_to_slot_type(c, &Type::Str, result_type, builder);
        incomings.push((out, builder.current_block));
        builder.terminate(Terminator::Jump(merge_bb));
        if let Some(next) = next_bb {
            builder.switch_to(next);
        }
    }
    builder.switch_to(merge_bb);
    builder.emit(Instruction::Phi { dst: result_dst, ty: result_type.clone(), incomings });
    Some(result_dst)
}

/// Whether some value a `field` slot holds, other than `null`, could be a `result`.
fn shares_a_shape(result: &Type, field: &Type) -> bool {
    fn holds(result: &Type, value: &Type) -> bool {
        match (result, value) {
            (Type::Union(members), _) => members.iter().any(|m| holds(m, value)),
            (Type::Map { value: held, .. }, Type::Object { fields, .. }) => {
                fields.values().all(|f| holds(held, f))
            }
            (_, Type::Union(members)) => members.iter().any(|m| holds(result, m)),
            (Type::Object { fields: want, .. }, Type::Object { fields, .. }) => {
                want.len() == fields.len()
                    && want.iter().all(|(k, w)| fields.get(k).is_some_and(|f| holds(w, f)))
            }
            (Type::Array(want), Type::Array(element)) => holds(want, element),
            _ => value.may_overlap(result) || (value.is_numeric() && result.is_numeric()),
        }
    }
    match field {
        Type::Union(members) => {
            let mut values = members.iter().filter(|m| !matches!(m, Type::Null)).peekable();
            values.peek().is_none() || values.any(|m| holds(result, m))
        }
        _ => holds(result, field),
    }
}

/// PERFORMANCE.md § Nullable record fields in sums (issue #87 stage 3): read `object["name"]` straight off a `*SumNode` receiver that the
/// borrowed narrowed-slot fast path does not serve — an un-narrowed sum or `S | Null` value (a
/// param, a call result, a map read), a sub-union-narrowed local, or a narrowed top-level `val`
/// read from a closure. Before, codegen's `Index` materialized the receiver's whole subtree into a
/// map to look one key up (O(subtree) per read). Now:
///   - a null `S | Null` receiver reads `Null`;
///   - a receiver whose static type proves the variant (a variant record) reads the field at its
///     constant offset with no tag test;
///   - otherwise a tag switch over the variants that carry the field reads it at each one's offset
///     (a variant without it reads `Null`, the safe-access rule); when every variant carries it,
///     the last one needs no test.
/// A packed-pointer field (a recursive child, a nullable record) whose every arm is the same
/// pointer (or null) stays BORROWED, exactly like the narrowed fast path; any arm that converts
/// (a scalar boxed into a `T | Null` union, a child materialized into a wider union) makes every
/// arm OWNED (+1) and the merge is registered.
pub(crate) fn try_lower_sum_field_read(
    object: &TypedExpr,
    name: &str,
    result_type: &Type,
    builder: &mut FuncBuilder,
    ctx: &mut LowerCtx,
) -> Option<Temp> {
    if !sum_field_read_applies(object, name, builder, ctx) {
        return None;
    }
    let recv = sum_field_read_receiver(object, builder, ctx)?;
    let recv_ty = recv.ty();
    let nullable_recv = is_nullable_sum(&recv_ty);
    let sum_ty = Type::sum_canon(&crate::repr::nullable_sum(&recv_ty).unwrap_or_else(|| recv_ty.clone()));
    let disc_key = crate::repr::sum_type_discriminant_of(&sum_ty)?;
    let self_name = crate::repr::sum_recursive_self_name(&sum_ty);
    let Type::Union(variants) = &sum_ty else { return None };
    // The variant the receiver's static type proves (a narrowed variant record), if any.
    let proven: Option<String> = match &object.ty() {
        Type::Object { fields, .. } => match fields.get(&disc_key) {
            Some(Type::StrLit(s)) => Some(s.clone()),
            _ => None,
        },
        _ => None,
    };
    // The variants the receiver's STATIC type admits (a narrowed sub-union read at its stored sum
    // only ever holds the sub-union's variants); `None` = every variant of the sum.
    let disc_of = |v: &Type| match v {
        Type::Object { fields, .. } => match fields.get(&disc_key) {
            Some(Type::StrLit(d)) => Some(d.clone()),
            _ => None,
        },
        _ => None,
    };
    let static_discs: Option<Vec<String>> = match &object.ty() {
        Type::Union(ms) => {
            let ds: Option<Vec<String>> = ms.iter().filter(|m| !matches!(m, Type::Null)).map(&disc_of).collect();
            ds.filter(|d| !d.is_empty())
        }
        _ => None,
    };
    let admitted = |d: &String| {
        proven.as_ref().is_none_or(|p| p == d) && static_discs.as_ref().is_none_or(|ds| ds.contains(d))
    };
    let carriers: Vec<(String, Type)> = variants
        .iter()
        .filter_map(|v| match v {
            Type::Object { fields, .. } if fields.contains_key(name) => match disc_of(v) {
                Some(d) if admitted(&d) => Some((d, v.clone())),
                _ => None,
            },
            _ => None,
        })
        .collect();
    if carriers.is_empty() {
        return None;
    }
    let admitted_count = variants.iter().filter_map(&disc_of).filter(|d| admitted(d)).count();
    // A result that cannot hold `Null` (the checker proved every admitted variant carries the
    // field) gets no Null arm: the last carrier is read unconditionally.
    let result_nullable = matches!(result_type, Type::Null | Type::TypeVar(_))
        || matches!(result_type, Type::Union(ms) if ms.iter().any(|m| matches!(m, Type::Null | Type::TypeVar(_))));
    let every_variant = proven.is_some() || carriers.len() == admitted_count || !result_nullable;
    // The FieldGet `(obj_ty, result_ty)` of one carrier: a recursive child reads as the child sum
    // (`S` / `S | Null`, `obj_ty` the sum); any other field reads at its own type off the variant
    // (a variant record's own `Named(B) | Null` slot reads as the unrolled `B | Null`).
    let field_read = |variant: &Type| -> (Type, Type) {
        let Type::Object { fields, .. } = variant else { unreachable!() };
        let fty = fields.get(name).cloned().unwrap_or(Type::Null);
        if let Some(n) = self_name.as_deref() {
            if matches!(&fty, Type::Named(x) if x == n) {
                return (sum_ty.clone(), sum_ty.clone());
            }
            if Type::is_nullable_named(&fty, n) {
                return (sum_ty.clone(), super::coerce::nullable_sum_slot_ty(&sum_ty));
            }
        }
        if Type::nullable_named_name(&fty).is_some() {
            return (variant.clone(), Type::Union(vec![variant.clone(), Type::Null]));
        }
        (variant.clone(), fty)
    };
    let packed_ptr = |t: &Type| {
        crate::repr::sum_type_eligible(t) || is_nullable_sum(t) || is_nullable_sealed_record(t)
    };
    // Borrowed regime: every arm is a packed pointer that reaches the result unchanged (or null).
    let borrowed = packed_ptr(result_type)
        && carriers.iter().all(|(_, v)| {
            let (_, fty) = field_read(v);
            packed_ptr(&fty) && !type_repr_differs(&fty, result_type)
        });

    let recv_t = lower_expr(&recv, builder, ctx);
    // A receiver whose physical temp is still the boxed union it was narrowed from: project it
    // into the sum first (a fresh +1, owned by this scope).
    let phys = builder.temp_types.get(&recv_t).cloned().unwrap_or_else(|| recv_ty.clone());
    let recv_t = if crate::repr::sum_type_eligible(&phys) || is_nullable_sum(&phys) {
        recv_t
    } else {
        let d = builder.alloc_temp(recv_ty.clone());
        builder.emit(Instruction::Coerce { dst: d, src: recv_t, from_ty: phys, to_ty: recv_ty.clone() });
        d
    };

    let result_dst = builder.alloc_temp(result_type.clone());
    let merge_bb = builder.alloc_block("sfr_merge");
    let mut incomings: Vec<(Temp, BlockId)> = Vec::new();

    // One arm producing `Null` in the result representation.
    let null_arm = |builder: &mut FuncBuilder, incomings: &mut Vec<(Temp, BlockId)>| {
        let n = builder.const_temp(Const::Null);
        let out = coerce_to_slot_type(n, &Type::Null, result_type, builder);
        incomings.push((out, builder.current_block));
        builder.terminate(Terminator::Jump(merge_bb));
    };

    // `S | Null` receiver: null reads Null; the node is re-typed to `S` (identity) for the reads.
    // A narrowed receiver is read at its stored type, and needs no test where the narrowing left no null.
    let may_be_null = match &object.ty() {
        Type::Null | Type::TypeVar(_) => true,
        Type::Union(ms) => ms.iter().any(|m| matches!(m, Type::Null | Type::TypeVar(_))),
        _ => false,
    };
    let node = if nullable_recv {
        if may_be_null {
            let null_c = builder.const_temp(Const::Null);
            let is_null = builder.alloc_temp(Type::Bool);
            builder.emit(Instruction::Binary {
                dst: is_null,
                op: BinOp::Eq,
                lhs: recv_t,
                rhs: null_c,
                operand_ty: recv_ty.clone(),
                ty: Type::Bool,
            });
            let null_bb = builder.alloc_block("sfr_null");
            let nn_bb = builder.alloc_block("sfr_nn");
            builder.terminate(Terminator::CondJump { cond: is_null, then_block: null_bb, else_block: nn_bb });
            builder.switch_to(null_bb);
            null_arm(builder, &mut incomings);
            builder.switch_to(nn_bb);
        }
        let d = builder.alloc_temp(sum_ty.clone());
        builder.emit(Instruction::Coerce { dst: d, src: recv_t, from_ty: recv_ty.clone(), to_ty: sum_ty.clone() });
        d
    } else {
        recv_t
    };

    let n = carriers.len();
    for (i, (disc, variant)) in carriers.iter().enumerate() {
        let unconditional = every_variant && i + 1 == n;
        let next_bb = if unconditional {
            None
        } else {
            let cond = builder.alloc_temp(Type::Bool);
            builder.emit(Instruction::SumTagEq { dst: cond, val: node, sum_ty: sum_ty.clone(), disc_value: disc.clone() });
            let hit_bb = builder.alloc_block("sfr_hit");
            let next = builder.alloc_block("sfr_next");
            builder.terminate(Terminator::CondJump { cond, then_block: hit_bb, else_block: next });
            builder.switch_to(hit_bb);
            Some(next)
        };
        let (fobj_ty, fty) = field_read(variant);
        let v = builder.alloc_temp(fty.clone());
        builder.emit(Instruction::FieldGet {
            dst: v,
            object: node,
            field: name.to_string(),
            obj_ty: fobj_ty,
            result_ty: fty.clone(),
        });
        let out = if !shares_a_shape(result_type, &fty) {
            // Narrowing leaves the receiver typed as the sum, so this arm may be one it ruled out,
            // with no conversion between the two types: go through the dynamic form.
            let any = Type::TypeVar(u32::MAX);
            let boxed = coerce_to_slot_type(v, &fty, &any, builder);
            coerce_to_slot_type(boxed, &any, result_type, builder)
        } else if borrowed {
            coerce_to_slot_type(v, &fty, result_type, builder)
        } else if packed_ptr(&fty) && !type_repr_differs(&fty, result_type) {
            // The same pointer in the result: take the arm's own reference.
            let o = coerce_to_slot_type(v, &fty, result_type, builder);
            o
        } else if is_rc_type(&fty) {
            // A heap field (String / Array / sealed record) is a borrowed interior pointer: retain
            // it; a box into a union result wraps that reference without another retain.
            coerce_to_slot_type(v, &fty, result_type, builder)
        } else {
            // A scalar (boxed fresh into a union result), or a packed pointer converted (boxed /
            // materialized) into a wider union: a fresh value.
            coerce_to_slot_type(v, &fty, result_type, builder)
        };
        incomings.push((out, builder.current_block));
        builder.terminate(Terminator::Jump(merge_bb));
        if let Some(next) = next_bb {
            builder.switch_to(next);
        }
    }
    if !every_variant {
        null_arm(builder, &mut incomings);
    }
    builder.switch_to(merge_bb);
    builder.emit(Instruction::Phi { dst: result_dst, ty: result_type.clone(), incomings });
    Some(result_dst)
}

/// Returns true when `expr` is guaranteed to produce a RAW NullableRecord pointer (not a boxed
/// TaggedVal). The repr analysis seeds `Packed(NullableRecord)` for exactly these cases; this
/// predicate mirrors that logic at lowering time so the NullableRecord FieldGet path only fires
/// when the physical value is actually a nullable `*T` pointer.
///
/// Cases that produce a raw pointer:
/// - `LocalGet` with NullableRecord type: params/vars are type-seeded `Packed(NullableRecord)`.
/// - `Index` on a `{String: T}` Map container: `lin_map_get` returns a raw `T*` or null.
///
/// Everything else (e.g. `lin_object_get` on an unsealed Object) returns a `TaggedVal*` (boxed
/// union); those must fall through to the existing materialize → lin_map_get path.
/// `obj["f"]` where `obj` is a map-backed (non-packable) record and `f` is a sealed-record-ARRAY
/// field: codegen's `read_sealed_array_slot_owned` returns an owned (+1) packed array.
fn boxed_obj_sealed_array_read(obj_ty: &Type, key: &TypedExpr, result_ty: &Type) -> bool {
    matches!(obj_ty, Type::Object { .. })
        && Type::sealed_fields(obj_ty).is_none()
        && matches!(key, TypedExpr::StringLit(..))
        && Type::sealed_array_elem(result_ty).is_some()
}

pub(crate) fn is_raw_nullable_ptr_expr(expr: &TypedExpr) -> bool {
    if crate::repr::nullable_sealed_record(&expr.ty()).is_none() {
        return false;
    }
    match expr {
        TypedExpr::LocalGet { .. } => true,
        // A CALL result / `if` / `match` / block value whose static type is `R | Null` is the raw
        // nullable `*R` (call results are coerced to the callee's declared return repr, branch phis
        // carry the raw pointer), so `g()["v"]` takes the null-guarded offset path rather than the
        // boxed general Index, which misread the raw struct pointer as a `TaggedVal` and yielded
        // `null` (#266).
        TypedExpr::Call { .. } | TypedExpr::If { .. } | TypedExpr::Match { .. } | TypedExpr::Block { .. } => true,
        TypedExpr::Index { object: container, key, .. } => {
            matches!(container.ty(), Type::Map { .. })
                // A string-keyed read of a UNION receiver (`person["addr"]` over `NP | Err`): codegen's tag-dispatch union read
                // projects the field into a raw nullable struct (#384), so a chained `person["addr"]["street"]` takes the
                // null-guarded offset path rather than reading the raw pointer as a `TaggedVal`.
                || crate::repr::union_nullable_record_read(&container.ty(), &key.ty(), &expr.ty())
                // A string-keyed read of an OPEN (unsealed) record field whose type is `R | Null` (a generic wrapper `{ "v": T }`
                // instantiated with `P | Null`): codegen's concrete open-object arm projects the slot into a raw nullable struct
                // (#371), so a chained `w["v"]["x"]` takes the null-guarded offset path and is not registered a second time as a box.
                || (matches!(container.ty(), Type::Object { sealed: false, .. }) && crate::rc_exact::open_object_key_ty(&key.ty()))
                // A `(R | Null)[]` element read: codegen's array arm projects the element box into a raw
                // nullable struct (`finish_owned_box_result`, #187), so `arr[i]["v"]` / `f(arr[i])` see a
                // raw pointer, not a `TaggedVal` (the boxed Index path returned `null`).
                || (crate::repr::array_like_container(&container.ty())
                    && !matches!(key.as_ref(), TypedExpr::StringLit(..)))
                // `(T | Null)["field"]` over a raw nullable receiver lowers to the null-guarded
                // offset FieldGet below, whose merged result is itself a raw nullable pointer
                // (a chain like `t["l"]["v"]` over a recursive `Tree | Null`, PERFORMANCE.md § Nullable records).
                || (matches!(key.as_ref(), TypedExpr::StringLit(..))
                    && crate::repr::nullable_sealed_record(&container.ty()).is_some()
                    && is_raw_nullable_ptr_expr(container))
                // A sealed-record container's nullable-record FIELD read (`obj["level1"]` where the
                // field is `R | Null`) lowers to a `FieldGet` yielding the raw slot pointer
                // (repr `Packed(NullableRecord)`), so a chained `obj["level1"]["level2"]` must also
                // take the null-guarded offset path rather than the boxed general Index.
                || matches!(key.as_ref(), TypedExpr::StringLit(name, _, _)
                    if Type::sealed_fields(&container.ty()).is_some_and(|f| f.contains_key(name.as_str())))
                // A nullable-record field read off a sum / `S | Null` receiver (PERFORMANCE.md § Nullable record fields in sums,
                // `try_lower_sum_field_read`) yields the raw slot pointer too, so `e["meta"]["line"]`
                // on an un-narrowed sum takes the null-guarded offset path.
                || (matches!(key.as_ref(), TypedExpr::StringLit(..))
                    && (crate::repr::sum_type_eligible(&container.ty())
                        || crate::repr::nullable_sum(&container.ty()).is_some()))
        }
        _ => false,
    }
}

/// True when `is target` on a `val_ty` held as a nullable pointer is answered by the pointer alone:
/// `target` is `Null`, or the whole of what is left besides `Null`.
fn decided_by_null_test(val_ty: &Type, target: &Type) -> bool {
    let record = Type::nullable_record_fields(val_ty);
    let sum = crate::repr::nullable_sum(val_ty);
    if record.is_none() && sum.is_none() {
        return false;
    }
    if matches!(target, Type::Null) {
        return true;
    }
    match target {
        Type::Object { fields, .. } => record.as_ref() == Some(fields),
        _ => sum.as_ref() == Some(target),
    }
}

/// If `ty` is a MAP type (`{ K: V }`), or a `V | Null` union whose sole non-null member is a map,
/// return a reference to that map type. (`None` for record/array/scalar — not a map container.)
fn as_map_ty(ty: &Type) -> Option<&Type> {
    match ty {
        Type::Map { .. } => Some(ty),
        Type::Union(members) => {
            let mut map_ty: Option<&Type> = None;
            for m in members {
                match m {
                    Type::Null => {}
                    Type::Map { .. } if map_ty.is_none() => map_ty = Some(m),
                    // Any non-null, non-map member (or a second map) → not a clean `Map | Null`.
                    _ => return None,
                }
            }
            map_ty
        }
        _ => None,
    }
}

/// The VALUE type of an intermediate index level `parent[key]` for auto-vivification, derived from
/// the PARENT container's static type — NOT from the `Index`'s `result_type`, which the checker can
/// erase to a bare `TypeVar` for a map-of-map read (`m[a][b]` → `TypeVar | Null`), losing the map
/// shape. The parent's type is the authoritative source: indexing a `Map { value, .. }` yields
/// `value`. We vivify `parent[key]` only when (a) the parent IS a map container and (b) that
/// `value` is ITSELF a map — i.e. an intermediate map LEVEL we can auto-create when absent. A map
/// whose value is a non-map (the final leaf set's parent, e.g. `{ String: Int32 }`) is handled by
/// the recursion's base level, not here; a record/array parent returns `None` (records are total;
/// arrays can't be vivified by key).
pub(super) fn vivifiable_level_map_ty(parent_ty: &Type) -> Option<Type> {
    let Type::Map { value, .. } = as_map_ty(parent_ty)? else {
        return None;
    };
    // The level's own type is `*value`; it is a vivifiable MAP level only if it is itself a map.
    if as_map_ty(value).is_some() {
        Some((**value).clone())
    } else {
        None
    }
}

/// The map type of a receiver typed `{ K: V } | Null`, where a read of it can be a read of the map:
/// not where the value is one the union read converts (a packed record or a sum).
fn map_behind_null(obj_ty: &Type, key_ty: &Type, result_ty: &Type) -> Option<Type> {
    let Type::Union(vs) = obj_ty else { return None };
    let [a, b] = vs.as_slice() else { return None };
    let map = match (a, b) {
        (Type::Null, m) | (m, Type::Null) => m,
        _ => return None,
    };
    let Type::Map { key, value, .. } = map else { return None };
    let converted = |t: &Type| {
        is_sealed_scalar_repr(t) || is_nullable_sealed_record(t) || crate::repr::sum_type_eligible(t) || is_nullable_sum(t)
    };
    let key_fits = if key.is_integer() { key_ty.is_integer() } else { key_ty.is_string_ish() };
    (key_fits && is_union_ty(result_ty) && !converted(value) && !converted(result_ty)).then(|| map.clone())
}

/// Whether `object` is a variable holding `M | Null` for the map type `obj_ty` of the write.
fn is_nullable_map_var(object: &TypedExpr, obj_ty: &Type) -> bool {
    let TypedExpr::LocalGet { ty: Type::Union(vs), .. } = object else { return false };
    matches!(obj_ty, Type::Map { .. })
        && vs.len() == 2
        && vs.iter().any(|v| matches!(v, Type::Null))
        && vs.contains(obj_ty)
}

/// Whether evaluating `e` may assign a variable. A variable read before `e` then has to hold its value.
fn may_assign_a_var(e: &TypedExpr, ctx: &LowerCtx) -> bool {
    ctx.effects.of_body(&[], e).may_assign_vars()
}

/// The box a union variable holds, without a reference of its own, and its type. The caller reads it
/// after everything else it evaluates.
fn lower_var_box_borrowed(object: &TypedExpr, builder: &mut FuncBuilder, ctx: &mut LowerCtx) -> (Temp, Type) {
    let TypedExpr::LocalGet { slot, ty, .. } = object else { unreachable!("only a variable is read this way") };
    if ctx.global_var_slots.contains(slot) {
        let gty = ctx.global_val_slots.get(slot).cloned().unwrap_or_else(|| ty.clone());
        if is_union_ty(&gty) {
            ensure_entry_init(*slot, builder, ctx);
            let dst = builder.alloc_temp(gty.clone());
            builder.emit(Instruction::GlobalValGet { dst, slot: *slot, ty: gty.clone(), immutable: false });
            return (dst, gty);
        }
    } else if let Some(cell_ty) = builder.cell_slots.get(slot).cloned() {
        if let (true, Some(&cell)) = (is_union_ty(&cell_ty), builder.slots.get(slot)) {
            let dst = builder.alloc_temp(cell_ty.clone());
            builder.emit(Instruction::CellGet { dst, cell, ty: cell_ty.clone() });
            return (dst, cell_ty);
        }
    }
    let held = lower_expr(object, builder, ctx);
    let held_ty = builder.temp_types.get(&held).cloned().unwrap_or_else(|| ty.clone());
    (held, held_ty)
}

/// `m[k][i] = v` where `m[k]` is a nullable READ of a stored array or map (`{ String: T[] }` map read, or
/// any `T[] | Null` value) and the checker typed the write target as the non-null `T[]` (#149).
/// The object temp is a boxed `T[] | Null`; the write must go into the STORED array, not a copy, and
/// an absent key must be a no-op (an out-of-range set on an empty array is one). So: take an
/// independent +1 on the stored array (CloneBox, unbox the clone, free its shell — the unboxed
/// pointer is the SAME array the container holds) when present, or a fresh empty array when null,
/// and phi the two owned arrays. Returns `None` when the object is not a nullable box of a plain
/// array; otherwise the container and the `is_null` flag (absent key).
fn lower_nullable_array_container(
    object: &TypedExpr,
    obj_ty: &Type,
    builder: &mut FuncBuilder,
    ctx: &mut LowerCtx,
) -> Option<(Temp, Temp)> {
    if !matches!(obj_ty, Type::Array(_) | Type::Map { .. }) {
        return None;
    }
    let oty = object.ty();
    let Type::Union(vs) = &oty else { return None };
    if !vs.iter().any(|v| matches!(v, Type::Null)) {
        return None;
    }
    let cur = lower_expr(object, builder, ctx);
    let null_c = builder.const_temp(Const::Null);
    let is_null = builder.alloc_temp(Type::Bool);
    builder.emit(Instruction::Binary {
        dst: is_null,
        op: BinOp::Eq,
        lhs: cur,
        rhs: null_c,
        operand_ty: oty.clone(),
        ty: Type::Bool,
    });
    let create_block = builder.alloc_block("nset_create");
    let have_block = builder.alloc_block("nset_have");
    let merge_block = builder.alloc_block("nset_merge");
    builder.terminate(Terminator::CondJump { cond: is_null, then_block: create_block, else_block: have_block });
    let result_dst = builder.alloc_temp(obj_ty.clone());
    let mut incomings: Vec<(Temp, BlockId)> = Vec::new();

    builder.switch_to(create_block);
    let empty_expr = if matches!(obj_ty, Type::Array(_)) {
        TypedExpr::MakeArray { elements: Vec::new(), spreads: Vec::new(), ty: obj_ty.clone(), span: object.span() }
    } else {
        TypedExpr::MakeObject {
            fields: Vec::new(),
            spreads: Vec::new(),
            computed_fields: Vec::new(),
            order: Vec::new(),
            spread_shadows: Vec::new(),
            ty: obj_ty.clone(),
            span: object.span(),
        }
    };
    let empty = lower_expr(&empty_expr, builder, ctx);
    incomings.push((empty, builder.current_block));
    builder.terminate(Terminator::Jump(merge_block));

    builder.switch_to(have_block);
    let cloned = builder.alloc_temp(oty.clone());
    builder.emit(Instruction::Copy { dst: cloned, src: cur });
    let arr = builder.alloc_temp(obj_ty.clone());
    builder.emit(Instruction::Coerce { dst: arr, src: cloned, from_ty: oty.clone(), to_ty: obj_ty.clone() });
    incomings.push((arr, builder.current_block));
    builder.terminate(Terminator::Jump(merge_block));

    builder.switch_to(merge_block);
    builder.emit(Instruction::Phi { dst: result_dst, ty: obj_ty.clone(), incomings });
    Some((result_dst, is_null))
}

/// Lower an intermediate index-assignment level as GET-OR-CREATE so a nested write
/// `m[k1][k2]…[kn] = v` succeeds even when intermediate map levels are absent (auto-vivification).
///
/// `object` is the `object` operand of an `IndexSet` (or, recursively, of a parent get-or-create) —
/// i.e. an `Index { parent, key, result_type }` read whose `result_type` is a MAP level (possibly
/// `Map | Null`). Instead of the plain read (which yields `Null` and makes the downstream
/// `lin_map_set` a no-op — the silent-write footgun), this emits:
///
/// ```text
///   t = parent[key]                  ; Index read (Map | Null)
///   if t == null:                    ; absent intermediate
///       m = {}                       ; MakeObject — empty map of the level's value (map) type
///       parent[key] = m              ; IndexSet store-back (retains m)
///       result = box m to (Map|Null) ; same union repr as the read
///   else:
///       result = t                   ; existing map, already owned
/// ```
///
/// The `parent` is itself lowered via `lower_index_get_or_create` so EVERY non-final map level is
/// vivified (outermost-first). The leaf set is the caller's actual `IndexSet` — not vivified.
///
/// Returns a temp of the SAME type/representation the plain read would produce (an owned
/// `Map | Null` box), so the caller's downstream `IndexSet` is unchanged — only it is now
/// guaranteed non-null. Returns `None` (caller falls back to `lower_expr`) when `object` is not a
/// vivifiable map-level index (e.g. a record-field or array-element intermediate).
fn lower_index_get_or_create(
    object: &TypedExpr,
    builder: &mut FuncBuilder,
    ctx: &mut LowerCtx,
) -> Option<(Temp, Type)> {
    let TypedExpr::Index { object: parent, key, .. } = object else {
        return None;
    };
    // The intermediate level `parent[key]` must be a MAP whose value is ITSELF a map — derived from
    // the PARENT's static type (the `Index`'s own `result_type` can be an erased `TypeVar | Null`
    // for a map-of-map read). `level_map_ty` is the real value-map type of THIS level (what we
    // create/return); the recursion result carries the level's real `Map` shape for shaping.
    let level_map_ty = vivifiable_level_map_ty(&parent.ty())?;
    // The read/return repr for this level: `Map | Null` of the real level map type. This replaces
    // any erased `TypeVar | Null` so the Index/IndexSet/CloneBox all see a concrete map shape.
    let read_ty = Type::Union(vec![level_map_ty.clone(), Type::Null]);

    // Lower the PARENT container, recursively vivifying any deeper intermediate map level. The
    // recursion returns `(temp, real_parent_map_ty)`; a non-vivifiable parent bottoms out at the
    // base container (`LocalGet`/etc.) whose REAL type is `parent.ty()`. The parent's real map type
    // becomes the `obj_ty` we index, so codegen routes the map get/set correctly even when the
    // typed-AST type was erased.
    //
    // We use the parent as a BORROWED write-through base (the read + store-back below write into it
    // without taking ownership), so for a base container we take the borrowed load — NOT the owning
    // `lower_expr`, whose retain would be unbalanced against the single scope-exit release here
    // (over-release → premature free of the container, e.g. a TCO param re-borrowed every iteration).
    let (parent_temp, parent_obj_ty) = match lower_index_get_or_create(parent, builder, ctx) {
        Some((t, ty)) => (t, ty),
        None => {
            let t = lower_container_base_borrowed(parent, builder, ctx)
                .unwrap_or_else(|| lower_expr(parent, builder, ctx));
            (t, parent.ty())
        }
    };

    // Read the current value at parent[key]. A RAW Index (borrowed interior pointer) for the
    // null-test + reuse — NOT the owning CloneBox the generic read path adds; ownership is
    // re-established per-branch below. Lower the key after the base so the borrowed base read
    // strictly dominates the index.
    let key_temp = lower_expr(key, builder, ctx);
    let cur = builder.alloc_temp(read_ty.clone());
    builder.emit(Instruction::Index {
        dst: cur,
        object: parent_temp,
        key: key_temp,
        obj_ty: parent_obj_ty.clone(),
        key_ty: key.ty(),
        result_ty: read_ty.clone(),
    nonneg: false,
                proven_inbounds: false,
    });

    // Null test: `cur == null`.
    let null_c = builder.const_temp(Const::Null);
    let is_null = builder.alloc_temp(Type::Bool);
    builder.emit(Instruction::Binary {
        dst: is_null,
        op: BinOp::Eq,
        lhs: cur,
        rhs: null_c,
        operand_ty: read_ty.clone(),
        ty: Type::Bool,
    });

    let create_block = builder.alloc_block("viv_create");
    let have_block = builder.alloc_block("viv_have");
    let merge_block = builder.alloc_block("viv_merge");
    builder.terminate(Terminator::CondJump {
        cond: is_null,
        then_block: create_block,
        else_block: have_block,
    });

    let result_dst = builder.alloc_temp(read_ty.clone());
    let mut incomings: Vec<(Temp, BlockId)> = Vec::new();

    // --- create branch: build an empty map, store it back, box it to the read's union repr ---
    builder.switch_to(create_block);
    // Fresh empty map of THIS level's map type — its key-kind (int vs string) and nested value
    // type come straight from `level_map_ty`, so deeper writes target the right shape.
    let fresh = builder.alloc_temp(level_map_ty.clone());
    builder.emit(Instruction::MakeObject {
        dst: fresh,
        fields: Vec::new(),
        spreads: Vec::new(),
        computed_fields: Vec::new(),
        order: Vec::new(),
        ty: level_map_ty.clone(),
        stack: false,
    });
    // RC: a CONCRETE-value map store (`emit_map_set` general path) is RC-NEUTRAL on the inner — it
    // boxes the pointer, `lin_map_set` retains it, then the transient box is released (retain +1 then
    // release -1 net zero). So the slot's owning reference is the one `rc_insert` hands over at the
    // `IndexSet` (a consume of `fresh`'s class), as for any stored value; `fresh` stays live for the
    // merge value (moved into the union box below), so the pass retains it first.
    // Store it back into parent[key] (re-using the SAME borrowed parent temp and a fresh key temp).
    let store_key = lower_expr(key, builder, ctx);
    builder.emit(Instruction::IndexSet {
        object: parent_temp,
        key: store_key,
        value: fresh,
        obj_ty: parent_obj_ty.clone(),
        key_ty: key.ty(),
        val_ty: level_map_ty.clone(),
        nonneg: false,
        proven_inbounds: false,
    });
    // Box the fresh map into this level's `Map | Null` representation. The concrete→union Coerce
    // (codegen `lin_box_map`) MOVES `fresh`'s pointer into the box WITHOUT a retain, so the box owns
    // `fresh`'s construction +1. Transfer ownership: unregister `fresh`, register the box. The map's
    // two references are now the parent slot (from the Retain above) and this merge box.
    let boxed = coerce_to_slot_type(fresh, &level_map_ty, &read_ty, builder);
    let create_val = boxed;
    // The boxed value transfers its single +1 up to the enclosing scope (the Phi result); keep it
    // across the branch-scope pop.
    let create_pred = builder.current_block;
    incomings.push((create_val, create_pred));
    builder.terminate(Terminator::Jump(merge_block));

    // --- have branch: the existing map; take an independent owned reference (CloneBox), exactly
    // as the generic union read path does, so the merge owns a +1 box not a borrowed interior. ---
    builder.switch_to(have_block);
    let owned = builder.alloc_temp(read_ty.clone());
    builder.emit(Instruction::Copy { dst: owned, src: cur });
    let have_val = owned;
    let have_pred = builder.current_block;
    incomings.push((have_val, have_pred));
    builder.terminate(Terminator::Jump(merge_block));

    // --- merge: phi the two owned union boxes; register the result owned once. ---
    builder.switch_to(merge_block);
    builder.emit(Instruction::Phi {
        dst: result_dst,
        ty: read_ty.clone(),
        incomings,
    });
    Some((result_dst, read_ty))
}

/// Lower all statements in a block scope. Returns the list of packed-elem-view slot keys
/// that were registered into `ctx.packed_elem_slots` during PATH-2 look-ahead. The CALLER is
/// responsible for removing these entries AFTER it has also lowered the block expression —
/// the packed views must survive until the block_expr is fully lowered so that field reads on
/// those slots can go through `try_lower_packed_elem_field` instead of materializing.
pub(crate) fn lower_block_stmts(
    stmts: &[TypedStmt],
    block_expr: Option<&TypedExpr>,
    builder: &mut FuncBuilder,
    ctx: &mut LowerCtx,
) -> Vec<usize> {
    use std::collections::HashMap;

    let chosen = super::splice::choose(stmts, block_expr, builder, ctx);
    builder.splice_candidates.extend(chosen);

    // Collect the set of "inner fn slots" — Val stmts whose value is a Function literal and
    // that are NOT already pre-registered as module-level functions (global_fn_slots).
    let mut inner_fn_indices: HashMap<usize, usize> = HashMap::new(); // slot → stmt index
    for (i, stmt) in stmts.iter().enumerate() {
        if let TypedStmt::Val { slot, value: TypedExpr::Function { .. }, .. } = stmt {
            if !ctx.global_fn_slots.contains_key(slot) {
                inner_fn_indices.insert(*slot, i);
            }
        }
    }

    if inner_fn_indices.is_empty() {
        // Fast path: no inner function stmts — lower sequentially, with inline PATH-2
        // packed-elem-stmt view look-ahead for eligible `val slot = sealed_arr[i]` bindings.
        // At each Val stmt, stmts before position `i` are already lowered, so their temps
        // are available. The look-ahead checks ONLY remaining stmts (stmts[i+1..]) and the
        // optional block_expr for whole-value uses of `slot`.
        let mut view_slots_added: Vec<usize> = Vec::new();
        let mut swapped_to = 0;
        for (i, stmt) in stmts.iter().enumerate() {
            if i < swapped_to {
                continue;
            }
            if let Some(swap) = super::swap::swap_at(&stmts[i..], block_expr, ctx) {
                if !builder.is_current_block_terminated() {
                    super::swap::lower_swap(&swap, builder, ctx);
                    swapped_to = i + swap.len;
                    continue;
                }
            }
            if let TypedStmt::Val { slot, value, ty, .. } = stmt {
                crate::lower::slice_view::note_private_list(*slot, value, &stmts[(i + 1)..], block_expr, builder, ctx);
                if *ty == value.ty() && crate::lower::slice_view::lower_view_binding(*slot, value, &stmts[(i + 1)..], block_expr, builder, ctx) {
                    continue;
                }
            }
            // PATH-2 packed-elem-stmt view: `val slot = sealed_arr[idx]` where slot is only
            // used for field reads in the remaining stmts + block_expr. Register a packed view
            // so the element is NEVER materialized; field reads go directly to SealedArrayFieldGet.
            if let TypedStmt::Val { slot, value: TypedExpr::Index { object, key, .. }, ty, .. } = stmt {
                if is_sealed_scalar_repr(ty) && is_sealed_scalar_array(&object.ty())
                    && !ctx.global_val_slots.contains_key(slot)
                {
                    let remaining = &stmts[(i + 1)..];
                    let expr_ok = block_expr.map(|e| elem_used_only_for_scalar_fields(*slot, e)).unwrap_or(true);
                    let stmts_ok = remaining.iter().all(|s| {
                        use lin_check::typed_ir::TypedStmt;
                        match s {
                            TypedStmt::Expr(e) => elem_used_only_for_scalar_fields(*slot, e),
                            TypedStmt::Val { value, .. } => elem_used_only_for_scalar_fields(*slot, value),
                            TypedStmt::Var { value, .. } => elem_used_only_for_scalar_fields(*slot, value),
                            TypedStmt::Destructure { value, .. } => elem_used_only_for_scalar_fields(*slot, value),
                            TypedStmt::ArrayDestructure { value, .. } => elem_used_only_for_scalar_fields(*slot, value),
                            TypedStmt::Import { .. } | TypedStmt::ForeignImport { .. } => true,
                        }
                    });
                    if expr_ok && stmts_ok && ctx.effects.view_survives(*slot, remaining, block_expr) {
                        // Lower the array base (borrowed if possible) and index key. Stmts[0..i]
                        // have already been lowered, so their temps are in builder.slots.
                        let (array_temp, index_temp) = if lower_container_base_borrowed_check(object, ctx) {
                            let idx_t = lower_expr(key, builder, ctx);
                            let arr_t = lower_container_base_borrowed(object, builder, ctx)
                                .unwrap_or_else(|| lower_expr(object, builder, ctx));
                            (arr_t, idx_t)
                        } else {
                            let arr_t = lower_expr(object, builder, ctx);
                            let idx_t = lower_expr(key, builder, ctx);
                            (arr_t, idx_t)
                        };
                        ctx.packed_elem_slots.insert(*slot, (array_temp, index_temp, ty.clone()));
                        view_slots_added.push(*slot);
                        // lower_stmt sees packed_elem_slots contains the slot and skips materialization.
                    }
                }
            }
            if builder.is_current_block_terminated() {
                break;
            }
            lower_stmt(stmt, builder, ctx);
        }
        // Return view slots to the caller (Block arm) so it can remove them AFTER lowering
        // the block expression — the packed views must stay live until then.
        return view_slots_added;
    }

    // Functions that capture each other (mutual recursion) form a strongly connected group,
    // lowered together.
    let order = fn_capture_order(stmts, &inner_fn_indices);
    lower_block_with_local_fns(stmts, &inner_fn_indices, &order, builder, ctx);
    // No packed-elem views were registered.
    vec![]
}

/// The lowering units of the inner function statements: single functions, and groups of
/// functions that capture each other, each after everything it captures (Tarjan SCCs, then a
/// topological order of the condensation; ascending slot order breaks ties).
fn fn_capture_order(stmts: &[TypedStmt], inner: &HashMap<usize, usize>) -> Vec<Vec<usize>> {
    use std::collections::HashSet;
    let mut slots: Vec<usize> = inner.keys().copied().collect();
    slots.sort_unstable();
    let deps = |slot: usize| -> Vec<usize> {
        match &stmts[inner[&slot]] {
            TypedStmt::Val { value: TypedExpr::Function { captures, .. }, .. } => captures
                .iter()
                .map(|c| c.outer_slot)
                .filter(|s| *s != slot && inner.contains_key(s))
                .collect(),
            _ => Vec::new(),
        }
    };
    struct Tarjan<'a> {
        deps: &'a dyn Fn(usize) -> Vec<usize>,
        index: HashMap<usize, usize>,
        low: HashMap<usize, usize>,
        stack: Vec<usize>,
        on: HashSet<usize>,
        next: usize,
        comps: Vec<Vec<usize>>,
    }
    impl Tarjan<'_> {
        fn visit(&mut self, v: usize) {
            self.index.insert(v, self.next);
            self.low.insert(v, self.next);
            self.next += 1;
            self.stack.push(v);
            self.on.insert(v);
            for w in (self.deps)(v) {
                if !self.index.contains_key(&w) {
                    self.visit(w);
                    let lw = self.low[&w];
                    let lv = self.low[&v];
                    self.low.insert(v, lv.min(lw));
                } else if self.on.contains(&w) {
                    let iw = self.index[&w];
                    let lv = self.low[&v];
                    self.low.insert(v, lv.min(iw));
                }
            }
            if self.low[&v] == self.index[&v] {
                let mut comp = Vec::new();
                while let Some(w) = self.stack.pop() {
                    self.on.remove(&w);
                    comp.push(w);
                    if w == v {
                        break;
                    }
                }
                comp.sort_unstable();
                self.comps.push(comp);
            }
        }
    }
    let mut t = Tarjan {
        deps: &deps,
        index: HashMap::new(),
        low: HashMap::new(),
        stack: Vec::new(),
        on: HashSet::new(),
        next: 0,
        comps: Vec::new(),
    };
    for &s in &slots {
        if !t.index.contains_key(&s) {
            t.visit(s);
        }
    }
    // Kahn's algorithm over the condensation. Zero-in-degree components start in ascending slot
    // order and newly ready ones are appended in ascending slot order, which for functions with no
    // cycle is exactly the order of a plain topological sort over the slots.
    let comps = t.comps;
    let comp_of: HashMap<usize, usize> = comps.iter().enumerate().flat_map(|(i, c)| c.iter().map(move |s| (*s, i))).collect();
    let mut succs: Vec<Vec<usize>> = vec![Vec::new(); comps.len()];
    let mut in_degree: Vec<usize> = vec![0; comps.len()];
    for (c, members) in comps.iter().enumerate() {
        let mut seen: HashSet<usize> = HashSet::new();
        for &m in members {
            for d in deps(m) {
                let dc = comp_of[&d];
                if dc != c && seen.insert(dc) {
                    succs[dc].push(c);
                    in_degree[c] += 1;
                }
            }
        }
    }
    let mut ready: Vec<usize> = (0..comps.len()).filter(|&c| in_degree[c] == 0).collect();
    ready.sort_unstable_by_key(|&c| comps[c][0]);
    let mut queue: std::collections::VecDeque<usize> = ready.into();
    let mut out: Vec<Vec<usize>> = Vec::new();
    while let Some(c) = queue.pop_front() {
        out.push(comps[c].clone());
        let mut newly: Vec<usize> = Vec::new();
        for &succ in &succs[c] {
            in_degree[succ] -= 1;
            if in_degree[succ] == 0 {
                newly.push(succ);
            }
        }
        newly.sort_unstable_by_key(|&c| comps[c][0]);
        queue.extend(newly);
    }
    out
}

/// Lower a group of mutually recursive local functions. They share one environment layout (the
/// captures of every member other than the members themselves), so a call between members is a
/// direct call that passes its own environment on, and no closure holds another: there is no
/// reference cycle. A member used as a value is built as an ordinary closure over that layout.
fn lower_fn_group(group: &[&TypedStmt], builder: &mut FuncBuilder, ctx: &mut LowerCtx) {
    let member_slots: Vec<usize> = group
        .iter()
        .filter_map(|s| if let TypedStmt::Val { slot, .. } = s { Some(*slot) } else { None })
        .collect();
    let mut shared: Vec<Capture> = Vec::new();
    for s in group {
        if let TypedStmt::Val { value: TypedExpr::Function { captures, .. }, .. } = s {
            for c in captures {
                if !member_slots.contains(&c.outer_slot) && !shared.iter().any(|x| x.outer_slot == c.outer_slot) {
                    shared.push(c.clone());
                }
            }
        }
    }
    let mut members: Vec<GroupMember> = Vec::new();
    for s in group {
        let TypedStmt::Val { slot, value: TypedExpr::Function { params, ret_type, .. }, .. } = s else { continue };
        let void_ret = matches!(ret_type, Type::Null | Type::Never);
        let ret = if super::func::local_keeps_declared_ret(shared.is_empty(), params, ret_type) {
            ret_type.clone()
        } else if !void_ret && !super::func::returns_raw_string(ret_type) {
            Type::TypeVar(u32::MAX)
        } else {
            ret_type.clone()
        };
        members.push(GroupMember {
            slot: *slot,
            fid: ctx.alloc_func_id(),
            params: params.iter().map(|p| p.ty.clone()).collect(),
            ret,
            closure_ty: Type::Function {
                params: params.iter().map(|p| p.ty.clone()).collect(),
                ret: Box::new(ret_type.clone()),
                required: params.iter().filter(|p| p.default.is_none()).count(),
                lset: lin_check::types::LambdaSet::Top,
                opaque: false,
            },
        });
    }
    let fn_group = std::rc::Rc::new(FnGroup { members, captures: shared });
    for (i, s) in group.iter().enumerate() {
        let mut stmt = (*s).clone();
        if let TypedStmt::Val { value: TypedExpr::Function { captures, .. }, .. } = &mut stmt {
            *captures = fn_group.captures.clone();
        }
        ctx.pending_group = Some((fn_group.clone(), fn_group.members[i].fid));
        lower_stmt(&stmt, builder, ctx);
        ctx.pending_group = None;
    }
}

/// `t` is a module-level value just loaded at its declared type, read by `expr` at `want`: apply the
/// same narrowing a local slot read does.
fn read_narrowed(t: Temp, expr: &TypedExpr, slot: usize, declared: &Type, want: &Type, builder: &mut FuncBuilder, ctx: &mut LowerCtx) -> Temp {
    if declared == want {
        return t;
    }
    builder.slots.insert(slot, t);
    let result = lower_expr(expr, builder, ctx);
    builder.slots.remove(&slot);
    result
}

/// Whether unboxing an `AnyVal` to `target`, which tests the value's kind, has checked all of it.
fn kind_test_covers(target: &Type, decl: &dyn Fn(&str) -> Option<Type>, depth: usize) -> bool {
    match target {
        Type::StrLit(_) | Type::IntLit(_) => false,
        t if t.is_any_val() || t.is_flat_scalar() => true,
        Type::Null | Type::Bool | Type::Str => true,
        // Nothing inside these can be walked.
        Type::Function { .. } | Type::Iterator(_) | Type::Stream(_) | Type::Shared(_) | Type::Promise(_) | Type::Opaque(..) => true,
        Type::Array(element) => element.is_any_val(),
        Type::Map { key, value, .. } => !key.is_integer() && value.is_any_val(),
        Type::Union(members) => members.iter().all(|m| kind_test_covers(m, decl, depth + 1)),
        Type::Named(n) if depth < 4 => decl(n).is_some_and(|body| kind_test_covers(&body, decl, depth + 1)),
        _ => false,
    }
}

/// `e` typed `String`, when it reads a record field by a written name and every value the field can
/// hold is a string: for a use that only compares it, the string itself does, with no box around it.
pub(crate) fn as_string_read(e: &TypedExpr) -> Option<TypedExpr> {
    // The checker widens a union of literals to `String` around the read.
    let e = match e {
        TypedExpr::Coerce { expr, to: Type::Str, .. } => expr.as_ref(),
        _ => e,
    };
    let (TypedExpr::Index { object, result_type: Type::Union(values), .. }
    | TypedExpr::FieldGet { object, result_type: Type::Union(values), .. }) = e
    else {
        return None;
    };
    if matches!(e, TypedExpr::Index { key, .. } if !matches!(key.as_ref(), TypedExpr::StringLit(..))) {
        return None;
    }
    let is_record = |t: &Type| matches!(t, Type::Object { .. });
    let of_records = match object.ty() {
        Type::Union(members) => members.iter().all(is_record),
        t => is_record(&t),
    };
    if !of_records || !values.iter().all(|v| matches!(v, Type::Str | Type::StrLit(_))) {
        return None;
    }
    let mut read = e.clone();
    if let TypedExpr::Index { result_type, .. } | TypedExpr::FieldGet { result_type, .. } = &mut read {
        *result_type = Type::Str;
    }
    Some(read)
}

pub(crate) fn lower_expr(expr: &TypedExpr, builder: &mut FuncBuilder, ctx: &mut LowerCtx) -> Temp {
    // Attribute instructions emitted while lowering this expression to its source span (debug-only
    // metadata for DWARF line tables). Restore the enclosing span afterwards so instructions emitted
    // by the PARENT after this child returns (e.g. a Binary after its operands) get the parent's span,
    // not this child's. No effect on IR semantics or non-debug codegen.
    let saved_span = builder.current_span;
    builder.set_span(expr.span());
    let windowed = if builder.windows.is_empty() { None } else { lower_window_use(expr, builder, ctx) };
    let result = windowed.unwrap_or_else(|| lower_expr_inner(expr, builder, ctx));
    builder.current_span = saved_span;
    // Whichever temp a checked list arrives in, the element reads over it must test its tag.
    if matches!(expr, TypedExpr::LocalGet { slot, .. } if ctx.checked_source_slots.contains(slot)) {
        builder.checked_read_temps.insert(result);
    }
    if matches!(expr, TypedExpr::LocalGet { slot, .. } if ctx.record_pointer_slots.contains(slot)) {
        // The mark is a temp's, and the arm for any other storage reads the same list.
        let pointers = builder.alloc_temp(expr.ty());
        builder.emit(Instruction::Copy { dst: pointers, src: result });
        builder.record_pointer_temps.insert(pointers);
        return pointers;
    }
    result
}

/// Whether a conversion to `target` can keep a list whose owner may put into it what `target`
/// does not allow. A list of numbers is rebuilt where its storage differs.
fn may_share_wider(target: &Type) -> bool {
    match target {
        Type::Array(element) => !element.is_flat_scalar() && !element.is_any_val(),
        Type::Union(members) => members.iter().any(may_share_wider),
        _ => false,
    }
}

/// Whether every list `target` accepts is a tuple.
fn converts_tuple(target: &Type) -> bool {
    match target {
        Type::FixedArray(_) => true,
        Type::Union(members) => {
            members.iter().any(converts_tuple) && !members.iter().any(|m| matches!(m, Type::Array(_)))
        }
        _ => false,
    }
}

pub(crate) fn lower_expr_inner(expr: &TypedExpr, builder: &mut FuncBuilder, ctx: &mut LowerCtx) -> Temp {
    // A converted `concat` is one of these; `reverse` is taken as the call it is.
    if let Some(joined) = super::lower_joined_ranges(expr, builder, ctx) {
        return joined;
    }
    if let Some(joined) = super::bulk_append::lower_record_concat(expr, builder, ctx) {
        return joined;
    }
    let through_narrowed = match expr {
        TypedExpr::LocalGet { .. } | TypedExpr::Index { .. } | TypedExpr::FieldGet { .. } => super::narrowed_chain::lower_read(expr, builder, ctx),
        TypedExpr::IndexSet { .. } => super::narrowed_chain::lower_write(expr, builder, ctx),
        TypedExpr::Coerce { .. } | TypedExpr::StringInterp { .. } => super::narrowed_chain::lower_dynamic_use(expr, builder, ctx),
        _ => None,
    };
    if let Some(result) = through_narrowed {
        return result;
    }
    match expr {
        TypedExpr::IntLit(v, ty, _) => {
            // A literal typed as a `Number` parameter that no specialisation resolved (the boxed
            // original) is an ordinary default-width integer.
            let ty = if matches!(ty, Type::TypeVar(_)) {
                if i32::try_from(*v).is_ok() { Type::Int32 } else { Type::Int64 }
            } else {
                ty.clone()
            };
            builder.const_temp(Const::Int(*v, ty))
        }
        TypedExpr::FloatLit(v, ty, _) => {
            builder.const_temp(Const::Float(*v, ty.clone()))
        }
        TypedExpr::StringLit(s, _, _) => {
            // StrLit is Str at runtime (ADR-010): always lower to an owned Str temp.
            let t = builder.const_temp(Const::Str(s.clone()));
            t
        }
        TypedExpr::BoolLit(b, _) => {
            builder.const_temp(Const::Bool(*b))
        }
        TypedExpr::NullLit(_) => {
            builder.const_temp(Const::Null)
        }

        TypedExpr::Fault { message, .. } => {
            let msg = builder.const_temp(Const::Str(message.clone()));
            let dst = builder.alloc_temp(Type::Null);
            builder.emit(Instruction::Call { dst, callee: CallTarget::Named("lin_type_fault".to_string()), args: vec![msg], ret_ty: Type::Null });
            builder.terminate(Terminator::Unreachable);
            let post = builder.alloc_block("fault_post");
            builder.diverged_blocks.insert(post);
            builder.switch_to(post);
            dst
        }

        TypedExpr::LocalGet { slot, ty, span } => {
            // PATH-1: a packed-array element VIEW slot read as a WHOLE value (not a `p["field"]`
            // const-offset read, which `try_lower_packed_elem_field` already intercepts upstream).
            // Materialize a fresh +1 sealed struct from the recorded `(array, index)` — the same
            // value the generic `Index` path would have produced — and own it for scope-exit release.
            // This is the fallback for any non-field use of the param (passing it whole, storing it).
            if let Some((array, index, elem_ty)) = ctx.packed_elem_slots.get(slot).cloned() {
                let dst = builder.alloc_temp(elem_ty.clone());
                builder.emit(Instruction::Index {
                    dst,
                    object: array,
                    key: index,
                    obj_ty: Type::Array(Box::new(elem_ty.clone())),
                    key_ty: Type::Int64,
                    result_ty: elem_ty.clone(),
                nonneg: false,
                proven_inbounds: false,
                });
                return dst;
            }
            // Top-level mutable `var` (module global): ALWAYS load via GlobalValGet, never a
            // cached local temp — a preceding closure call may have mutated the global. (A
            // top-level immutable `val` can use the local-temp fast path below.)
            if ctx.global_var_slots.contains(slot) {
                let gty = ctx.global_val_slots.get(slot).cloned().unwrap_or_else(|| ty.clone());
                ensure_entry_init(*slot, builder, ctx);
                let dst = builder.alloc_temp(gty.clone());
                // Top-level `var` read: mutable global, never foldable (`immutable: false`).
                builder.emit(Instruction::GlobalValGet { dst, slot: *slot, ty: gty.clone(), immutable: false });
                if literal_union_narrowing(&gty, ty) {
                    return box_literal_narrowed_read(dst, &gty, ty, builder);
                }
                // The global holds the var's declared representation; narrow to the requested
                // concrete type if this use wants one (e.g. an AnyVal global read as Int32).
                let narrowed = is_union_ty(&gty) && !is_union_ty(ty);
                // Stage 3: NullableRecord global `var x: T | Null` read at type `T` (post null-check).
                let narrowed_from_nullable = is_nullable_sealed_record(&gty) && is_sealed_scalar_repr(ty);
                // PERFORMANCE.md § Nullable sums: a `S | Null` global read at a narrower type (`S`, a variant, `Null`).
                if is_nullable_sum(&gty) && &gty != ty {
                    let d = builder.alloc_temp(ty.clone());
                    builder.emit(Instruction::Coerce { dst: d, src: dst, from_ty: gty.clone(), to_ty: ty.clone() });
                    return d;
                }
                if sum_read_narrowed(&gty, ty) {
                    let d = builder.alloc_temp(ty.clone());
                    builder.emit(Instruction::Coerce { dst: d, src: dst, from_ty: gty.clone(), to_ty: ty.clone() });
                    return d;
                }
                if narrowed {
                    // Narrow the loaded box to the requested concrete type. Unboxing (Coerce)
                    // does not add a reference, so the narrowed concrete value aliases the
                    // box's inner payload. Owning read at the CONCRETE representation: retain
                    // the inner in place, so it survives a later global reassignment
                    // (release-old) and is freed at scope exit (`rc_insert` adds the retain —
                    // not a box clone).
                    let d = builder.alloc_temp(ty.clone());
                    builder.emit(Instruction::Coerce { dst: d, src: dst, from_ty: gty.clone(), to_ty: ty.clone() });
                    return d;
                }
                if narrowed_from_nullable {
                    // Identity ptr cast (NullableRecord → PackedStruct): retain and own.
                    let d = builder.alloc_temp(ty.clone());
                    builder.emit(Instruction::Coerce { dst: d, src: dst, from_ty: gty.clone(), to_ty: ty.clone() });
                    return d;
                }
                // Not narrowed: the loaded value is the global's box. Owning read clones it so
                // the reader owns its own box (concrete rc globals retain in place).
                return dst;
            }
            // Heap-cell slot (mutably-captured var): load the current value through the cell.
            if let Some(cell_ty) = builder.cell_slots.get(slot).cloned() {
                if let Some(&cell) = builder.slots.get(slot) {
                    let dst = builder.alloc_temp(cell_ty.clone());
                    builder.emit(Instruction::CellGet { dst, cell, ty: cell_ty.clone() });
                    if literal_union_narrowing(&cell_ty, ty) {
                        return box_literal_narrowed_read(dst, &cell_ty, ty, builder);
                    }
                    // The cell holds the var's DECLARED representation; if this use wants a
                    // narrower concrete type (e.g. a captured `var x: UInt32 | Null` read as
                    // UInt32 after a null-check), unbox it — mirroring the global-var and local-slot
                    // branches. Without this the boxed `TaggedVal*` flows out where an unboxed scalar
                    // is expected (arithmetic / a scalar-param call), which the verifier rejects.
                    let narrowed = is_union_ty(&cell_ty) && !is_union_ty(ty);
                    let narrowed_from_nullable =
                        is_nullable_sealed_record(&cell_ty) && is_sealed_scalar_repr(ty);
                    // PERFORMANCE.md § Nullable sums: a `S | Null` cell read at a narrower type.
                    if is_nullable_sum(&cell_ty) && &cell_ty != ty {
                        let d = builder.alloc_temp(ty.clone());
                        builder.emit(Instruction::Coerce { dst: d, src: dst, from_ty: cell_ty.clone(), to_ty: ty.clone() });
                        return d;
                    }
                    if sum_read_narrowed(&cell_ty, ty) {
                        let d = builder.alloc_temp(ty.clone());
                        builder.emit(Instruction::Coerce { dst: d, src: dst, from_ty: cell_ty.clone(), to_ty: ty.clone() });
                        return d;
                    }
                    if narrowed || narrowed_from_nullable {
                        let d = builder.alloc_temp(ty.clone());
                        builder.emit(Instruction::Coerce {
                            dst: d, src: dst, from_ty: cell_ty.clone(), to_ty: ty.clone(),
                        });
                        return d;
                    }
                    // Owning read: take an independently-owned copy of the loaded value so it
                    // survives a later reassignment of the cell (release-old on CellSet) and is
                    // released at scope exit. Concrete rc: retain in place. Union: clone the box
                    // (the reader owns its OWN TaggedVal*, so releasing it at scope exit never
                    // frees the cell's box).
                    return dst;
                }
            }
            if let Some(&t) = builder.slots.get(slot) {
                // If the slot holds a boxed (AnyVal/union) value but this use wants a concrete
                // type — e.g. an AnyVal param narrowed to String inside a match arm — unbox it.
                let stored_ty = builder.temp_types.get(&t).cloned().unwrap_or_else(|| ty.clone());
                // ADR-010: a raw `String`/`Int32` slot read at a literal UNION it was narrowed to
                // (`c is StopId`, `StopId = "r" | "o"`): the union is boxed, so box the value.
                if literal_union_narrowing(&stored_ty, ty) {
                    return box_literal_narrowed_read(t, &stored_ty, ty, builder);
                }
                // A sealed record slot read at a different sealed record layout (a plain record narrowed by a
                // structural `is` to a type with other field types) is projected into the narrowed layout; the
                // slot's own struct has other offsets.
                // A map slot read as a record (a map narrowed by `is Named`) is projected the same way.
                let record_layout_differs = is_sealed_scalar_repr(&stored_ty) && Type::sealed_fields(&stored_ty) != Type::sealed_fields(ty);
                let map_as_record = matches!(stored_ty, Type::Map { .. });
                if !is_union_ty(&stored_ty) && (record_layout_differs || map_as_record) && is_sealed_scalar_repr(ty) {
                    let d = builder.alloc_temp(ty.clone());
                    builder.emit(Instruction::Coerce { dst: d, src: t, from_ty: stored_ty.clone(), to_ty: ty.clone() });
                    return d;
                }
                let narrowed = is_union_ty(&stored_ty) && !is_union_ty(ty);
                let stored_ty_for_proj = stored_ty.clone();
                // Stage 3 NullableRecord: a `T | Null` slot read at type `T` (the non-null
                // branch after a `?? default` or explicit null-check). The Coerce is an identity
                // ptr cast (NullableRecord → PackedStruct carry the same raw pointer; the branch
                // guarantees non-null). Like `narrowed_to_sealed` (union projection), the Coerce
                // seeds a fresh `Packed(PackedStruct)` for the dst (no allocation, just re-typing),
                // so retain the underlying struct and register it as an owned read.
                let narrowed_from_nullable = is_nullable_sealed_record(&stored_ty)
                    && is_sealed_scalar_repr(ty);
                // A union narrowed to a SEALED scalar record is a PROJECTION (`sealed_project_from`):
                // the Coerce ALLOCATES a FRESH +1 owned struct (retaining the source's heap fields),
                // NOT a borrowed alias of the box's inner. So it must be registered owned but NOT
                // additionally retained — the read-retain below is for the borrowed-unbox case (a
                // union narrowed to String/Array aliases the box's inner heap payload, which the
                // retain takes a reference to). Retaining a freshly-projected struct adds a +1 that
                // never balances (only one scope-exit release runs), leaking the struct every read —
                // the `match trip is Trip => trip["dep"]` arm-narrowing leak (ASan-confirmed, both
                // recursive and non-recursive).
                // A union narrowed to a sealed-record ARRAY is likewise a fresh +1 projection
                // (`sealed_array_project_owned`: a retained keep-packed buffer or a rebuilt array).
                // An unsealed `Object` target is `lin_to_map`ped (a fresh +1 map; conv table: Unbox -> Fresh).
                let narrowed_to_sealed = narrowed
                    && (is_sealed_scalar_repr(ty) || is_sealed_scalar_array(ty) || matches!(ty, Type::Object { .. }));
                // PERFORMANCE.md § Nullable sums: a `S | Null` slot read at a narrower type (`S`, a variant record, `Null`),
                // or a `*SumNode` slot read at `S | Null`.
                if (is_nullable_sum(&stored_ty) || is_nullable_sum(ty)) && &stored_ty != ty {
                    let d = builder.alloc_temp(ty.clone());
                    builder.emit(Instruction::Coerce { dst: d, src: t, from_ty: stored_ty.clone(), to_ty: ty.clone() });
                    return d;
                }
                if sum_read_narrowed(&stored_ty, ty) {
                    let d = builder.alloc_temp(ty.clone());
                    builder.emit(Instruction::Coerce { dst: d, src: t, from_ty: stored_ty.clone(), to_ty: ty.clone() });
                    return d;
                }
                // A boxed union (`Ex | Error`, `Ex | Null`) read at a narrower SUM-eligible union (`Ex`,
                // after `is Error`/`is Null` narrowing) is physically a boxed value but the use
                // site's type says `*SumNode` — without a projection every consumer reads the
                // `TaggedVal*` as a node (#159: `Ex.fromJson(..)` narrowed into `Ex | Null` took the
                // `else` arm / read garbage). Project into a fresh +1 `*SumNode`, registered owned.
                let narrowed_to_sum = !narrowed
                    && is_union_ty(&stored_ty)
                    && crate::repr::sum_type_eligible(ty)
                    && !crate::repr::sum_type_eligible(&stored_ty);
                let t = if narrowed || narrowed_from_nullable || narrowed_to_sum {
                    let dst = builder.alloc_temp(ty.clone());
                    builder.emit(Instruction::Coerce {
                        dst, src: t, from_ty: stored_ty, to_ty: ty.clone(),
                    });
                    dst
                } else {
                    t
                };
                if narrowed_to_sum {
                } else if narrowed_to_sealed {
                    // Fresh +1 projection: register for scope-exit release, no retain.
                } else if narrowed && is_fresh_nr_projection(&stored_ty_for_proj, ty) {
                    // A boxed union read at a `T | Null` sealed-record type is a FRESH +1 `nr_proj`
                    // projection, exactly like `narrowed_to_sealed`: register it, no extra retain.
                } else if narrowed_from_nullable {
                    // Identity ptr cast (NullableRecord → PackedStruct); retain the underlying
                    // struct so the owning read balances against the scope-exit release.
                } else if is_rc_type(ty) || is_nullable_sealed_record(ty) || is_nullable_sum(ty) {
                    // Pessimistically retain heap values on every read — rc_elide removes redundant pairs.
                    // A `T | Null` sealed record is a raw nullable heap pointer: it needs the same owning
                    // read, else returning a param (`(r: P | Null): P | Null => r`) hands the caller an
                    // unretained pointer it then releases (#136).
                }
                t
            } else if let Some((sym, _)) = ctx.import_fn_slots.get(slot).cloned() {
                if ctx.runtime_record_ret_slots.contains_key(slot) {
                    super::runtime_ffi::reject_indirect_use(&sym, "used as a value", *span);
                }
                // An imported top-level function (or FFI symbol) referenced as a VALUE rather
                // than called — e.g. passed as a `Function`-typed argument like
                // `router.serve(3000)` (desugared to `serve(router, 3000)`) or `arr.map(imported)`.
                // Without this branch the slot resolves to none of the call-position handling
                // above and falls through to the placeholder `else`, emitting NO instruction, so
                // codegen's arg collection silently DROPS the value (the "N args for an N+1-param
                // call" codegen error). Materialize it as a capture-less closure VALUE bound to the
                // external symbol — the codegen mirror of the local-named-function case below.
                let closure_ty = ty.clone();
                let dst = builder.alloc_temp(closure_ty.clone());
                builder.emit(Instruction::MakeNamedClosure {
                    dst,
                    sym,
                    ty: closure_ty.clone(),
                    thread_bound: ctx.thread_bound_imports.contains(slot),
                });
                dst
            } else if let Some((wrapper, val_ty)) = ctx.import_val_slots.get(slot).cloned() {
                // Imported non-function val: call its zero-arg wrapper to compute the value.
                let dst = builder.alloc_temp(val_ty.clone());
                builder.emit(Instruction::Call {
                    dst,
                    callee: CallTarget::Named(wrapper),
                    args: vec![],
                    ret_ty: val_ty.clone(),
                });
                read_narrowed(dst, expr, *slot, &val_ty, ty, builder, ctx)
            } else if let Some(gty) = ctx.global_val_slots.get(slot).cloned() {
                // A top-level val referenced where it isn't an in-scope temp (e.g. inside a
                // closure) — load it from its module global. Owning read: take an
                // independently-owned copy (concrete rc: retain; union: clone the box) and
                // register for scope-exit release.
                ensure_entry_init(*slot, builder, ctx);
                let dst = builder.alloc_temp(gty.clone());
                // Reached only when the slot is in global_val_slots but NOT global_var_slots
                // (the var branch above returns first), i.e. a top-level immutable `val` read
                // from inside a closure. Foldable: `immutable: true`.
                builder.emit(Instruction::GlobalValGet { dst, slot: *slot, ty: gty.clone(), immutable: !ctx.lazy_global_init });
                read_narrowed(dst, expr, *slot, &gty, ty, builder, ctx)
            } else if let Some(&fid) = ctx.global_fn_slots.get(slot) {
                // A top-level NAMED function referenced as a VALUE (not in call position):
                // e.g. passed as a `Function`-typed argument `combine(t, l, p, leaf)`, or stored
                // in a binding. Top-level fn vals are NOT published as module globals (they live
                // only as `main`'s SSA temps — see lower_module's global_val_slots scan, which
                // excludes Function vals), so inside any OTHER function the slot resolves to none
                // of the branches above. Without this it fell through to the placeholder `else`
                // and emitted NO instruction, so codegen's arg collection (filter_map over
                // temp_map) silently DROPPED the arg — "3 args for a 4-param call" → codegen
                // error for a recursive callee, segfault for a non-recursive one. Materialize the
                // named fn as a closure VALUE exactly as a lambda literal would (MakeClosure with
                // no captures), so codegen wraps it in the uniform boxed-ABI desc-ret stub.
                let closure_ty = ty.clone();
                let dst = builder.alloc_temp(closure_ty.clone());
                builder.emit(Instruction::MakeClosure {
                    dst,
                    func: fid,
                    captures: vec![],
                    capture_kinds: vec![],
                    ret_ty: closure_ty.clone(),
                    thread_bound: ctx.thread_bound_fns.contains(&fid),
                });
                dst
            } else if let Some(closure) = super::func::materialize_group_member(*slot, builder, ctx) {
                closure
            } else {
                // Slot not yet in scope — emit a placeholder null temp.
                // (Can happen for forward-declared functions resolved by codegen.)
                builder.alloc_temp(ty.clone())
            }
        }

        TypedExpr::LocalSet { slot, value, ty, .. } => {
            // #154: re-assigning a fresh scalar array literal to an `AnyVal` var builds it tagged.
            let retagged_value = if ty.is_any_val() || matches!(ty, Type::Array(i) if i.is_any_val()) {
                super::coerce::retag_fresh_literal_for_anyval(value)
            } else {
                None
            };
            let retagged_box;
            let value: &Box<TypedExpr> = match retagged_value {
                Some(re) => {
                    retagged_box = Box::new(re);
                    &retagged_box
                }
                None => value,
            };
            let slot_ty = match (builder.cell_slots.get(slot), builder.slots.get(slot)) {
                (Some(cell_ty), Some(_)) => cell_ty.clone(),
                _ => ctx.global_val_slots.get(slot).cloned().unwrap_or_else(|| ty.clone()),
            };
            let (val_temp, val_ty) = match super::coerce::try_lower_sum_literal(value, &slot_ty, builder, ctx) {
                Some(t) => (t, slot_ty.clone()),
                None => (lower_expr(value, builder, ctx), value.ty()),
            };
            // Heap-cell slot: write through the cell so captured closures see the update.
            if let Some(cell_ty) = builder.cell_slots.get(slot).cloned() {
                if let Some(&cell) = builder.slots.get(slot) {
                    // The cell owns an independent reference to its value, and the assignment
                    // expression's result is another; both are the ownership pass's to take.
                    let v = coerce_to_slot_type(val_temp, &val_ty, &cell_ty, builder);
                    builder.emit(Instruction::CellSet { cell, value: v, ty: cell_ty.clone() });
                    return v;
                }
            }
            // Module-global slot (a top-level `var`): write through the global so the update
            // is visible to closures and to later reads (which load via GlobalValGet). Coerce
            // to the global's declared representation first.
            if let Some(gty) = ctx.global_val_slots.get(slot).cloned() {
                let v = coerce_to_slot_type(val_temp, &val_ty, &gty, builder);
                ensure_entry_init(*slot, builder, ctx);
                // A LocalSet to a module-global slot is a `var` REASSIGNMENT (an immutable
                // `val` is single-store and never reaches LocalSet). Mutable → `immutable: false`.
                builder.emit(Instruction::GlobalValSet { slot: *slot, value: v, ty: gty.clone(), immutable: false });
                builder.slots.insert(*slot, v);
                return v;
            }
            // Plain SSA-temp slot (a `var` neither captured into a heap cell nor a module global).
            // Coerce the value to the slot's DECLARED representation before rebinding: a `var sts:
            // AnyVal` holds a boxed TaggedVal*, so a concrete reassignment (`sts = groups[g]`, an
            // unboxed array) must be boxed to match — otherwise a later read (and any join phi over
            // the slot) sees a raw pointer where a box is expected (type/representation mismatch,
            // wrong-tag reads). The slot's previous value was registered owned at its definition /
            // a prior reassignment; this new value becomes the slot's value. The OLD owned
            // reference is reconciled at the next control-flow join (an enclosing `if`/match merge
            // drops the superseded registrations — see `merge_var_slots`); within straight-line
            // code the slot simply advances to the new temp and both end up released at scope exit.
            if needs_owning(ty) {
                // The slot must OWN exactly ONE independent reference to its new value: a
                // reassignment from a BORROWED projection (`sts = groups[g]`, an interior array
                // pointer the container still owns) would otherwise leave the slot aliasing the
                // container's element, so releasing the slot at scope exit AND releasing the
                // container double-frees that element. `coerce_and_own_store` boxes/coerces to the
                // slot representation and takes a single owned reference (clone the box for unions
                // / retain in place for concrete rc), reclaiming any transient coercion shell —
                // mirroring the captured-cell var path. We register that ONE reference and return
                // the SAME temp as the assignment-expression result: a `var x = e` statement is
                // value-discarded (it is not consumed/released by an enclosing block result or a
                // `for` callback-return release, which only act on the BLOCK's final expression),
                // so the slot and the result safely share the single +1. The slot's single live
                // owner is reconciled across a branch at the join (`merge_var_slots`).
                let stored = coerce_to_slot_type(val_temp, &val_ty, ty, builder);
                builder.slots.insert(*slot, stored);
                return stored;
            }
            // Non-owning (scalar) slot: store the coerced value directly.
            let v = coerce_to_slot_type(val_temp, &val_ty, ty, builder);
            builder.slots.insert(*slot, v);
            v
        }

        TypedExpr::BinaryOp { left, op, right, result_type, .. } => {
            // `&&` / `||` are SHORT-CIRCUITING (spec §8): the RHS must only be evaluated when
            // the LHS does not already decide the result. Emit branch + merge + Phi control flow
            // (mirroring lower_if) rather than a bitwise and/or over two eagerly-lowered operands.
            if matches!(op, BinOp::And | BinOp::Or) {
                return lower_short_circuit(left, *op, right, result_type, builder, ctx);
            }
            // The operand type drives equality/comparison dispatch (e.g. object/array
            // deep equality); it differs from result_type for comparisons (which yield Bool).
            let (mut left_read, mut right_read) = (None, None);
            if matches!(op, BinOp::Eq | BinOp::NotEq) {
                (left_read, right_read) = (as_string_read(left), as_string_read(right));
            }
            let left = left_read.as_ref().unwrap_or(left);
            let right = right_read.as_ref().unwrap_or(right);
            let left_ty = left.ty();
            let right_ty = right.ty();
            let mut lhs = lower_expr(left, builder, ctx);
            let mut rhs = lower_expr(right, builder, ctx);
            let mut operand_ty = left_ty.clone();
            // TaggedVal* operand shells freshly boxed below (see the arith dyn-coerce branch).
            let mut fresh_operand_boxes: Vec<Temp> = Vec::new();

            // ARITHMETIC ops need concrete (unboxed) operands. If a side's STATIC type is a
            // union (AnyVal/TypeVar) while the other is concrete — e.g. a loop/closure param
            // typed `TypeVar` used as `Int32` in `total + i` — unbox it to the concrete operand
            // type first, or codegen runs an integer op on a raw pointer (crash). We do NOT do
            // this for equality/comparison ops: those have a dedicated union path in codegen
            // (lin_tagged_eq / lin_tagged_cmp) that tolerates boxed/null operands, and unboxing
            // a possibly-null AnyVal (e.g. `opts["k"] == true` where the key is absent) would be
            // unsound.
            // BITWISE ops (`& | ^ << >>`) need concrete integer operands too — same as
            // arithmetic. A boxed AnyVal/union operand (e.g. `acc ^ bytes[i]` where `bytes[i]`
            // projects an Int out of an AnyVal array) must be unboxed first, or codegen runs the
            // integer op on a raw `TaggedVal*` pointer (a codegen-time type-mismatch crash).
            if matches!(op, BinOp::Add | BinOp::Sub | BinOp::Mul | BinOp::Div | BinOp::Mod
                          | BinOp::BAnd | BinOp::BOr | BinOp::BXor | BinOp::Shl | BinOp::Shr) {
                // A DYNAMIC operand whose static type is still a bare `TypeVar` at lowering time —
                // the `AnyVal` wildcard (`TypeVar(u32::MAX)`) OR an unresolved/index-derived inference
                // var (e.g. `obj["k"]`, which may be Int, Float, or a missing-key Null) — must STAY
                // BOXED. Unboxing it to a concrete int would dereference a possibly-null payload and
                // crash (RAPTOR #5). A GENUINE resolved generic (a reduce accumulator, `total + i`
                // where `total` resolved to Int32, …) is a CONCRETE type by lowering time (post
                // monomorphization), NOT a `TypeVar`, so it is coerced/unboxed natively as before.
                // Box the concrete side to `AnyVal` too so BOTH operands arrive as `TaggedVal*`
                // pointers; codegen's tagged-arith gate then routes the op through the null-safe
                // `lin_tagged_arith` runtime path (preserving the runtime numeric family and
                // faulting cleanly on a non-numeric operand). Boxing the concrete side here — rather
                // than only marking `operand_ty` — is what makes codegen's `lv.is_pointer_value()`
                // gate fire for `10 + obj["k"]`, where the literal `10` would otherwise reach the op
                // as a raw scalar.
                // A union with an `AnyVal` member (`AnyVal | Int32`) is a dynamic box too (ADR-009).
                let is_dyn = |t: &Type| matches!(t, Type::TypeVar(_))
                    || matches!(t, Type::Union(ms) if ms.iter().any(|m| m.is_any_val()));
                let left_dyn = is_dyn(&left_ty);
                let right_dyn = is_dyn(&right_ty);
                if left_dyn || right_dyn {
                    let json = Type::TypeVar(u32::MAX);
                    // Box whichever side is concrete (NOT a TypeVar) into an AnyVal `TaggedVal*`; a
                    // side that is already a (possibly-boxed) TypeVar passes through unchanged.
                    // The fresh box is a TaggedVal* shell the tagged-arith op only READS and never
                    // takes ownership of — track it and reclaim the SHELL after the op (below), or
                    // it leaks per evaluation (the dominant RAPTOR query-phase arith leak, e.g.
                    // `acc + 100000` boxing `100000` every loop iteration). The inner payload is a
                    // scalar (no heap) or a String separately owned by its own scope.
                    if !left_dyn {
                        let boxed = coerce_to_slot_type(lhs, &left_ty, &json, builder);
                        if boxed != lhs { fresh_operand_boxes.push(boxed); }
                        lhs = boxed;
                    }
                    if !right_dyn {
                        let boxed = coerce_to_slot_type(rhs, &right_ty, &json, builder);
                        if boxed != rhs { fresh_operand_boxes.push(boxed); }
                        rhs = boxed;
                    }
                    operand_ty = json;
                } else {
                    operand_ty = if !is_union_ty(&left_ty) { left_ty.clone() }
                                 else if !is_union_ty(&right_ty) { right_ty.clone() }
                                 else { left_ty.clone() };
                    if is_union_ty(&left_ty) && !is_union_ty(&operand_ty) {
                        lhs = coerce_to_slot_type(lhs, &left_ty, &operand_ty, builder);
                    }
                    if is_union_ty(&right_ty) && !is_union_ty(&operand_ty) {
                        rhs = coerce_to_slot_type(rhs, &right_ty, &operand_ty, builder);
                    }
                }
            }
            let dst = builder.alloc_temp(result_type.clone());
            builder.emit(Instruction::Binary {
                dst,
                op: *op,
                lhs,
                rhs,
                operand_ty,
                ty: result_type.clone(),
            });
            dst
        }

        TypedExpr::UnaryOp { op, operand, result_type, .. } => {
            // Surface unary ops `~` (bitwise not) and `!` (logical not) both map to IR
            // `Not` (codegen emits `build_not`): for an i1, bitwise-not == logical-not.
            let ir_op = match op {
                lin_parse::ast::UnaryOp::BNot => crate::ir::UnaryOp::Not,
                lin_parse::ast::UnaryOp::Not => crate::ir::UnaryOp::Not,
                lin_parse::ast::UnaryOp::Neg => unreachable!("negation is desugared to `0 - x` by the checker"),
            };
            // For logical `!` whose operand is not statically Bool (e.g. a boxed
            // TypeVar), coerce/unbox to a raw i1 first so the Unary sees a real bool.
            let src = if matches!(op, lin_parse::ast::UnaryOp::Not)
                && !matches!(operand.ty(), Type::Bool)
            {
                lower_cond_as_bool(operand, builder, ctx)
            } else {
                lower_expr(operand, builder, ctx)
            };
            let dst = builder.alloc_temp(result_type.clone());
            builder.emit(Instruction::Unary {
                dst,
                op: ir_op,
                operand: src,
                ty: result_type.clone(),
            });
            dst
        }

        TypedExpr::Retag { expr, from, to, .. } => {
            let value = lower_expr(expr, builder, ctx);
            if !builder.is_current_block_terminated() {
                // The checker builds this from one list to another only for a spread and for an iterator's
                // items, which are not shared with the program as a list.
                let converted = match (from, to) {
                    (Type::Array(item), Type::Array(wanted)) => super::combinator::retag_list(value, item, wanted, to, builder),
                    _ => super::combinator::convert_for_written_union(value, from, to, builder),
                };
                if let Some(converted) = converted {
                    return converted;
                }
            }
            coerce_to_slot_type(value, from, to, builder)
        }

        TypedExpr::Coerce { expr, from, to, .. } => {
            if let Some(statement) = super::swap::discarded(expr, ctx).filter(|_| *to == Type::Null) {
                return lower_expr(&statement, builder, ctx);
            }
            super::call::note_widened_params(expr, from, to, builder, ctx);
            // CONSTRUCTION fast path (sealed-records Stage 1): a Coerce of an object LITERAL into a
            // sealed scalar record `{ … }: T` constructs the packed struct DIRECTLY (each scalar
            // field stored by offset), instead of building a boxed LinObject and then projecting
            // it (which would pay an object alloc + N lin_object_set + N lin_object_get). Only when
            // the literal has no spreads and provides every target field — otherwise fall through
            // to the general project-from-source coercion. The lowered MakeObject is tagged with
            // the SEALED target type so codegen lays it out as a struct.
            if let Some(t) = try_lower_sealed_literal(expr, to, builder, ctx) {
                return t;
            }
            if let Some(t) = super::coerce::try_lower_node_literal(expr, to, builder, ctx) {
                return t;
            }
            // #154: a fresh scalar array literal coerced to `AnyVal` is built tagged (no typed alias
            // can exist), so dynamic non-number stores work.
            let retagged = if to.is_any_val() {
                super::coerce::retag_fresh_literal_for_anyval(expr)
            } else if matches!(to, Type::Object { .. }) {
                super::coerce::retag_object_literal_fields(expr, to)
            } else {
                None
            };
            let (src, from_ty) = match &retagged {
                Some(re) => (lower_expr(re, builder, ctx), re.ty()),
                None => (lower_expr(expr, builder, ctx), from.clone()),
            };
            let dst = builder.alloc_temp(to.clone());
            builder.emit(Instruction::Coerce {
                dst,
                src,
                from_ty,
                to_ty: to.clone(),
            });
            // A projection / materialization Coerce that PRODUCES a sealed scalar record allocates
            // a FRESH owned struct (+1) — register it so scope-exit releases it (via the sealed
            // release path). The source keeps its own ownership. Materialization to a boxed object
            // is likewise a fresh owned value, already handled by the existing owning model for the
            // result temp's (object/union) type. Only the sealed-target case needs registering here
            // because `Coerce` does not otherwise register its result.
            if is_sealed_scalar_repr(to) {
            } else if is_sealed_scalar_array(from) && needs_owning(to) {
                // A sealed-record ARRAY coerced to AnyVal/Object[] (Stage 3 boundary) MATERIALIZES a
                // FRESH +1 tagged `LinArray*` (`sealed_array_to_tagged`). Register the result so the
                // owning model releases the materialized temp at scope exit (else it leaks — e.g.
                // `length(sealedArr)` whose `AnyVal` param coerces the array each call). The source
                // sealed array keeps its own ownership.
            } else if is_sealed_scalar_array(to) && needs_owning(to) {
                // An AnyVal/Object[] PROJECTED into a sealed-record array (the reverse boundary) is a
                // fresh +1 sealed array — register it for scope-exit release.
            } else if nested_sealed_repr_change(from, to) && needs_owning(to) {
                // A NESTED sealed structure projected from the boxed `AnyVal` view (Problem A / Stage
                // 3b): `partition`/`chunk` (`T[][]`) routed through the type-erased boxed fallback
                // returns a boxed result whose Coerce → `array_coerce_elementwise` rebuilds a FRESH
                // +1 outer tagged array (and fresh inner sealed arrays). Register it so the owning
                // model releases the whole structure at scope exit (else it leaks, ASan-confirmed).
                // Gated (matching codegen) on the SOURCE inner being a boxed view — a same-repr array
                // (e.g. a `Neighbor[]` literal) is NOT rebuilt and must not be double-registered.
            }
            dst
        }

        TypedExpr::Call { func, args, result_type, is_tail, partial, span, .. } => {
            match super::narrowed_chain::view_record_args(args, builder, ctx) {
                Some((args, slots)) => {
                    let result = lower_call(func, &args, result_type, false, *partial, *span, builder, ctx);
                    for slot in slots {
                        builder.slots.remove(&slot);
                    }
                    result
                }
                None => lower_call(func, args, result_type, *is_tail, *partial, *span, builder, ctx),
            }
        }

        TypedExpr::If { cond, then_br, else_br, result_type, .. } => {
            if let Some(chain) = super::extreme::chained(expr, ctx) {
                return lower_expr(&chain, builder, ctx);
            }
            lower_if(cond, then_br, else_br, result_type, builder, ctx)
        }

        TypedExpr::FromJson { tested: true, target, value, named_defs, .. } => {
            let value = lower_expr(value, builder, ctx);
            let viewed = builder.alloc_temp(Type::TypeVar(u32::MAX));
            builder.emit(Instruction::CallIntrinsic {
                dst: viewed,
                intrinsic: Intrinsic::FromJson { target: Box::new(target.clone()), named_defs: named_defs.clone(), view: true, tested: true, source: JsonSource::Value },
                args: vec![value],
                ret_ty: Type::TypeVar(u32::MAX),
            });
            viewed
        }

        TypedExpr::FromJson { check: true, target, value, named_defs, .. } => {
            let checked = lower_expr(value, builder, ctx);
            let declared = |n: &str| named_defs.iter().find(|(name, _)| name == n).map(|(_, body)| body.clone());
            if !target.contains_generic_var() && !kind_test_covers(target, &declared, 0) {
                let done = builder.alloc_temp(Type::Null);
                builder.emit(Instruction::CallIntrinsic {
                    dst: done,
                    intrinsic: Intrinsic::CheckShape { target: Box::new(target.clone()), named_defs: named_defs.clone() },
                    args: vec![checked],
                    ret_ty: Type::Null,
                });
            }
            let checked = if converts_tuple(target) || may_share_wider(target) {
                let converted = builder.alloc_temp(Type::TypeVar(u32::MAX));
                builder.emit(Instruction::CallIntrinsic {
                    dst: converted,
                    intrinsic: Intrinsic::ConvertContainer { target: Box::new(target.clone()) },
                    args: vec![checked],
                    ret_ty: Type::TypeVar(u32::MAX),
                });
                converted
            } else {
                checked
            };
            if !super::narrowed_chain::holds_union_container(target) {
                return checked;
            }
            let viewed = builder.alloc_temp(Type::TypeVar(u32::MAX));
            builder.emit(Instruction::CallIntrinsic {
                dst: viewed,
                intrinsic: Intrinsic::FromJson { target: Box::new(target.clone()), named_defs: named_defs.clone(), view: true, tested: false, source: JsonSource::Value },
                args: vec![checked],
                ret_ty: Type::TypeVar(u32::MAX),
            });
            viewed
        }

        TypedExpr::FromJson { target, value, result_type, named_defs, .. } => {
            lower_from_json(target, value, result_type, named_defs, builder, ctx)
        }

        TypedExpr::Match { scrutinee, arms, result_type, .. } => {
            lower_match(scrutinee, arms, result_type, builder, ctx)
        }

        TypedExpr::Block { stmts, expr, ty, span } => {
            if let Some(branched) = branch_before_field_read(stmts, expr, ty, *span) {
                return lower_expr(&branched, builder, ctx);
            }
            if let Some(walked) = super::combinator::literal_into_loop(stmts, expr, ty, *span, builder, ctx) {
                return lower_expr(&walked, builder, ctx);
            }
            if let Some(joined) = super::swap::joined_for_swap(stmts, expr, ty, *span, ctx) {
                return lower_expr(&joined, builder, ctx);
            }
            let outer_slots = builder.slots.clone();
            let cells_before = builder.created_cells.len();
            let block_start = builder.current_block;
            let view_slots = lower_block_stmts(stmts, Some(expr), builder, ctx);
            let result = if builder.is_current_block_terminated() {
                builder.alloc_temp(Type::Null)
            } else {
                lower_expr(expr, builder, ctx)
            };
            let ends_in_tail_call = builder.diverged_blocks.contains(&builder.current_block);
            // A `var` cell made inside this block is dead at the block's end, but the function-exit
            // `FreeCell` cannot reach it unless the block runs on the entry path. Free it here when it
            // was created in the block's start block (a branch of an `if`/`match`), or in a later block
            // that dominates the block's end and runs once (the merge block of an earlier
            // `val x = if ..`; #356 is the start-block case). Cells are refcounted: this only drops
            // the CREATOR's reference. A closure that outlives the block took its own
            // (`lower_function_expr` records `CaptureRelease::Cell` unless the closure is a
            // synchronous combinator callback), so `if b then (var n = 0; () => n) else ...` is
            // sound. Entry-block cells stay with the function-exit pass. A block that ends in a self
            // tail call is dead after the jump; its cells are freed ahead of that jump instead
            // (`free_cells_before_tail_call`).
            if block_start != BlockId(0) && !ends_in_tail_call && !builder.is_current_block_terminated() {
                let to_free: Vec<(Temp, Type)> = builder.created_cells[cells_before..]
                    .iter()
                    .filter(|(c, _, blk)| {
                        *c != result
                            && (*blk == block_start
                                || super::func::block_dominates_exit_acyclic(&builder.blocks, *blk, builder.current_block))
                    })
                    .map(|(c, ty, _)| (*c, ty.clone()))
                    .collect();
                for (cell, ty) in to_free {
                    builder.created_cells.retain(|(c, _, _)| *c != cell);
                    builder.emit(Instruction::FreeCell { cell, ty, stack: false });
                }
            }
            // Remove packed-elem-view entries NOW (after block_expr is lowered) so sibling/outer
            // blocks don't mis-resolve them. They must stay live through block_expr lowering so
            // that field reads on those slots can go through try_lower_packed_elem_field.
            for s in &view_slots {
                ctx.packed_elem_slots.remove(s);
            }
            // An OUTER `var` reassigned inside this block (a `LocalSet`) now binds the slot to a
            // freshly-owned temp registered in THIS block scope. That temp must SURVIVE the block
            // pop — the slot (an enclosing-scope var) still references it after the block, so
            // releasing it here would leave the slot dangling (use-after-free on the next read /
            // at the enclosing scope-exit release). Keep each such slot's current temp across the
            // pop so its +1 transfers up to the enclosing scope, which owns it from then on
            // (an enclosing `if`/match merge reconciles it at the join via `merge_var_slots`).
            let kept_slot_temps: Vec<Temp> = outer_slots
                .keys()
                .filter(|k| {
                    !stmts.iter().any(|s| stmt_defines_slot(s, **k))
                        && (stmts.iter().any(|s| stmt_reassigns_slot(s, **k)) || expr_reassigns_slot(expr, **k))
                })
                .filter_map(|k| builder.slots.get(k).copied())
                .collect();
            let mut keep = kept_slot_temps;
            keep.push(result);
            // Restore outer scope (block-local bindings don't leak), but PRESERVE outer slots
            // the block mutated: a `var` REASSIGNED inside the block (a `LocalSet`, e.g. `if c
            // then sts = e`) must keep its new value after the block — restoring the pre-block
            // temp would drop the write. A slot the block locally DEFINES (var/val/destructure)
            // gets a fresh distinct slot number not present in `outer_slots`, so the only outer
            // slots reached here are genuine outer bindings; we restore those untouched and keep
            // any that were reassigned. (`stmt_reassigns_slot` walks nested control flow so a
            // reassignment buried in an inner `if`/`match` is detected.)
            for (k, v) in &outer_slots {
                if !stmts.iter().any(|s| stmt_defines_slot(s, *k))
                    && !stmts.iter().any(|s| stmt_reassigns_slot(s, *k))
                    && !expr_reassigns_slot(expr, *k)
                {
                    builder.slots.insert(*k, *v);
                }
            }
            result
        }

        TypedExpr::Return { value, .. } => super::func::lower_return(value, builder, ctx),

        TypedExpr::Function { name, params, body, ret_type, captures, thread_bound, .. } => {
            lower_function_expr(name.as_deref(), params, body, ret_type, captures, *thread_bound, builder, ctx)
        }

        TypedExpr::MakeObject { fields, spreads, computed_fields, order, spread_shadows, ty, .. } => {
            // Fast path: when `ty` is a sealed record and the literal has no spreads or computed
            // fields, construct the packed struct directly via `try_lower_sealed_literal`.
            // This handles MakeObject nodes that the checker produced WITHOUT a wrapping Coerce
            // (e.g. a recursive named-type literal `{l: make(d-1), r: make(d-1)}` whose type
            // `Tree` resolves as sealed). Without this intercept the GENERAL path below would
            // materialise each sealed field VALUE to a boxed LinMap — the wrong representation
            // for a NullableRecord slot.
            if computed_fields.is_empty() {
                if let Some(t) = try_lower_sealed_literal(expr, ty, builder, ctx) {
                    return t;
                }
            }
            // This is the GENERAL (boxed) MakeObject path — a sealed scalar-record TARGET is
            // constructed directly as a packed struct elsewhere (`try_lower_sealed_literal`), so
            // here `ty` is always a boxed object/AnyVal. A field VALUE that is itself a sealed scalar
            // record is a packed struct, NOT a LinMap; storing it raw under TAG_RECORD makes the
            // object's serialize/release walk it as map entries → heap corruption. MATERIALIZE
            // each sealed field value to a boxed LinMap (sealed→AnyVal Coerce) first.
            // Entries are LOWERED (evaluated) in source order (ADR-027); an empty `order` (a
            // synthesized literal) uses the legacy spreads → fields → computed order.
            let entry_order = if order.is_empty() {
                lin_check::typed_ir::default_obj_entry_order(fields.len(), spreads.len(), computed_fields.len())
            } else {
                order.clone()
            };
            let mut lowered_fields_opt: Vec<Option<(String, Temp)>> = vec![None; fields.len()];
            let mut lowered_spreads_opt: Vec<Option<Temp>> = vec![None; spreads.len()];
            let mut lowered_computed_opt: Vec<Option<(Temp, Temp)>> = vec![None; computed_fields.len()];
            for entry in &entry_order {
                match *entry {
                    lin_check::typed_ir::ObjEntry::Field(fi) => {
                        let (k, v) = &fields[fi];
                        // #154: a fresh scalar array literal stored into a `{ String: AnyVal }` value
                        // slot is built tagged.
                        let retagged_v = if matches!(ty, Type::Map { value, .. } if value.is_any_val())
                            || matches!(ty, Type::Object { fields: tf, .. } if tf.get(k).is_some_and(|t| t.is_any_val()))
                        {
                            super::coerce::retag_fresh_literal_for_anyval(v)
                        } else {
                            None
                        };
                        let v = retagged_v.as_ref().unwrap_or(v);
                        let entered = match ty {
                            Type::Map { value, .. } => entering_slot(v, value).or_else(|| record_entering_map_slot(v, value)),
                            Type::Object { fields, .. } => fields.get(k).and_then(|slot| literal_entering_slot(v, slot)),
                            _ => None,
                        };
                        let v = entered.as_ref().unwrap_or(v);
                        let member = match ty {
                            Type::Map { value, .. } => Some(value.as_ref()),
                            Type::Object { fields, .. } => fields.get(k),
                            _ => None,
                        };
                        let (t, vty) = super::coerce::lower_member(v, member, builder, ctx);
                        let target = match ty {
                            Type::Object { fields, .. } => fields.get(k),
                            _ => None,
                        };
                        let slot_ty = match ty {
                            Type::Map { value, .. } => Some(value.as_ref()),
                            _ => target,
                        };
                        let t = match slot_ty {
                            Some(field_ty) => super::coerce::copy_map_record(t, &vty, field_ty, builder),
                            None => t,
                        };
                        let t = coerce_tuple_field_to_flat(t, &vty, target, builder);
                        let slot = match ty {
                            Type::Map { value, .. } => Some(value.as_ref()),
                            _ => target,
                        };
                        lowered_fields_opt[fi] = Some((k.clone(), record_into_boxed_slot(t, &vty, slot_takes_record(slot, &vty), builder)));
                    }
                    // A spread source that is a SEALED scalar record is a packed struct, NOT a LinObject;
                    // the MakeObject spread codegen (`lin_object_extend`/spread) walks it as a LinObject
                    // → null-ptr/heap corruption. MATERIALIZE it to a boxed LinObject first (sealed→AnyVal
                    // Coerce), so the spread sees the universal object representation. Stage 1 keeps
                    // spread on the "convert-to-boxed-view" path (design §3.5/§5).
                    lin_check::typed_ir::ObjEntry::Spread(si) => {
                        let s = &spreads[si];
                        let st = lower_expr(s, builder, ctx);
                        let sty = s.ty();
                        let hidden_collisions: Vec<String> = if matches!(ty, Type::Object { .. }) {
                            spread_shadows.get(si).cloned().unwrap_or_default()
                        } else {
                            Vec::new()
                        };
                        if !hidden_collisions.is_empty() {
                            let rest_ty = Type::TypeVar(u32::MAX);
                            let (src, src_ty) = if crate::repr::sum_type_eligible(&sty) || is_nullable_sum(&sty) {
                                let m = builder.alloc_temp(rest_ty.clone());
                                builder.emit(Instruction::Coerce { dst: m, src: st, from_ty: sty.clone(), to_ty: rest_ty.clone() });
                                (m, rest_ty.clone())
                            } else {
                                (st, sty.clone())
                            };
                            let dst = builder.alloc_temp(rest_ty);
                            builder.emit(Instruction::ObjectRest { dst, src, src_ty, exclude: hidden_collisions });
                            lowered_spreads_opt[si] = Some(dst);
                        } else if is_sealed_scalar_repr(&sty) {
                            let to = Type::object(match &sty {
                                Type::Object { fields, .. } => fields.clone().into(),
                                _ => unreachable!(),
                            });
                            let dst = builder.alloc_temp(to.clone());
                            builder.emit(Instruction::Coerce {
                                dst,
                                src: st,
                                from_ty: sty.clone(),
                                to_ty: to.clone(),
                            });
                            lowered_spreads_opt[si] = Some(dst);
                        } else if crate::repr::sum_type_eligible(&sty) || is_nullable_sum(&sty) {
                            // A `*SumNode` (or `S | Null`) spread source is not a LinObject either:
                            // box it (a fresh materialized map, or the null box) for the spread.
                            let to = Type::TypeVar(u32::MAX);
                            let dst = builder.alloc_temp(to.clone());
                            builder.emit(Instruction::Coerce { dst, src: st, from_ty: sty.clone(), to_ty: to.clone() });
                            lowered_spreads_opt[si] = Some(dst);
                        } else {
                            lowered_spreads_opt[si] = Some(st);
                        }
                    }
                    // Runtime-computed key–value pairs (only present for Map-typed literals).
                    lin_check::typed_ir::ObjEntry::Computed(ci) => {
                        let (key_expr, val_expr) = &computed_fields[ci];
                        let kt = lower_expr(key_expr, builder, ctx);
                        let entered = match ty {
                            Type::Map { value, .. } => entering_slot(val_expr, value).or_else(|| record_entering_map_slot(val_expr, value)),
                            _ => None,
                        };
                        let val_expr = entered.as_ref().unwrap_or(val_expr);
                        let vt = lower_expr(val_expr, builder, ctx);
                        let slot = match ty {
                            Type::Map { value, .. } => Some(value.as_ref()),
                            _ => None,
                        };
                        let vty = val_expr.ty();
                        let vt = record_into_boxed_slot(vt, &vty, slot_takes_record(slot, &vty), builder);
                        lowered_computed_opt[ci] = Some((kt, vt));
                    }
                }
            }
            let lowered_fields: Vec<(String, Temp)> = lowered_fields_opt.into_iter()
                .map(|f| f.expect("MakeObject order must cover every field")).collect();
            let lowered_spreads: Vec<Temp> = lowered_spreads_opt.into_iter()
                .map(|s| s.expect("MakeObject order must cover every spread")).collect();
            let lowered_computed: Vec<(Temp, Temp)> = lowered_computed_opt.into_iter()
                .map(|c| c.expect("MakeObject order must cover every computed field")).collect();
            let dst = builder.alloc_temp(ty.clone());
            builder.emit(Instruction::MakeObject {
                dst,
                fields: lowered_fields,
                spreads: lowered_spreads,
                computed_fields: lowered_computed,
                order: entry_order,
                ty: ty.clone(),
                // Default heap; the escape-analysis pass (escape.rs) flips this to `true` only for
                // an all-scalar sealed record it PROVES non-escaping.
                stack: false,
            });
            dst
        }

        TypedExpr::MakeArray { elements, spreads, ty, span } => {
            if spreads.is_empty() {
                if let Some(parts) = crate::split_literals::split(elements, ty, *span, &mut ctx.next_slot) {
                    return lower_expr(&parts, builder, ctx);
                }
            }
            // A recursive sum's own `S[]` field (`"items": [ ... ]` inside an `S` literal) is typed
            // with the cycle-breaking `Named(S)` element: build it as the sum array it is, or its
            // elements are pushed untagged and every read-back faults (#736).
            let resolved_sum_arr = match ty {
                Type::Array(inner) => match inner.as_ref() {
                    Type::Named(n) => Type::unique_sum_alias_body(n).map(|b| Type::Array(Box::new(b))),
                    _ => None,
                },
                _ => None,
            };
            let ty = resolved_sum_arr.as_ref().unwrap_or(ty);
            // #154: nested fresh scalar array literals inside an `AnyVal[]` literal are built tagged.
            let retagged_elems: Option<Vec<TypedExpr>> = if matches!(ty, Type::Array(i) if i.is_any_val()) {
                Some(elements.iter().map(|e| super::coerce::retag_fresh_literal_for_anyval(e).unwrap_or_else(|| e.clone())).collect())
            } else {
                None
            };
            let elements = retagged_elems.as_ref().unwrap_or(elements);
            let elem_ty = match ty {
                // Arrays of ALL-SCALAR sealed records (Stage 3): contiguous UNBOXED elements. Keep
                // the SEALED element type so each element is lowered to its packed-struct
                // representation; codegen's MakeArray copies each element's field payload into the
                // contiguous sealed-array buffer (no per-element box). Heap-field element records
                // are NOT sealed-scalar-arrays (gated) and fall to the boxed branch below.
                Type::Array(inner) if is_sealed_scalar_array(ty) => *inner.clone(),
                // Arrays of HEAP-FIELD sealed records stay BOXED (Stage 3b deferred): store each
                // element as a boxed `LinMap` (the universal AnyVal element representation). Lower
                // the element type to the UNSEALED object form so `coerce_to_slot_type` inserts a
                // sealed→AnyVal MATERIALIZATION per element (the sealed struct is NOT a LinMap —
                // pushing it raw under TAG_RECORD makes the array's release/serialize walk it as
                // map entries → heap corruption).
                Type::Array(inner) if is_sealed_scalar_repr(inner) => match inner.as_ref() {
                    Type::Object { fields, .. } => Type::object(fields.clone().into()),
                    _ => unreachable!(),
                },
                // KEEP: UNBOXED SUM TYPE (unboxed-sumtype Stage 1): a `Shape[]` is a BOXED `Object[]`
                // (the union element representation). Lower the element slot type to the dynamic AnyVal
                // wildcard so each element (a SumNode) is MATERIALIZED to a boxed `LinObject` by
                // `coerce_to_slot_type` (the codegen Coerce reads the SumNode repr and materializes).
                // The read-back (`compile_ir_index`, sum result) projects each boxed element back into
                // a fresh SumNode, keeping the repr consistent end-to-end.
                Type::Array(inner) if crate::repr::sum_type_eligible(inner) => Type::TypeVar(u32::MAX),
                // PERFORMANCE.md § Nullable sums: a `(S | Null)[]` is likewise a boxed array; each raw nullable `*SumNode`
                // element is boxed (null box / materialized map) into the AnyVal element slot.
                Type::Array(inner) if is_nullable_sum(inner) => Type::TypeVar(u32::MAX),
                Type::Array(inner) => *inner.clone(),
                // A fixed-length array whose positions all have ONE numeric type is also a `T[]`
                // (nested in a list, or as a member of a union, with no conversion on the way), and
                // `T[]` reads and writes a packed buffer: build it as one.
                Type::FixedArray(positions) if spreads.is_empty() && uniform_flat_scalar(positions).is_some() => {
                    uniform_flat_scalar(positions).unwrap()
                }
                // Any other fixed-length array (`[T1, T2, ...]`, §5.3) is stored as a TAGGED (AnyVal)
                // array: each element boxes to a TaggedVal*, and index reads unbox per the
                // positional result type.
                Type::FixedArray(_) => Type::TypeVar(u32::MAX),
                _ => Type::Null,
            };
            // Sealed-scalar-array (Stage 3): each element is lowered into its packed sealed-struct
            // representation and remains OWNED. Codegen's MakeArray COPIES each element's scalar
            // field payload into the contiguous buffer (no retain — scalar fields carry no RC), and
            // the source struct is released at scope exit. So we do NOT transfer ownership into the
            // container (the array has its own copy of the bytes, not the struct pointer).
            let sealed_arr = is_sealed_scalar_array(ty);
            // Coerce each element to the array's element representation. For an AnyVal/union
            // element type (heterogeneous array) this boxes each concrete element to a
            // TaggedVal*, so codegen can push them uniformly.
            // Each concrete element boxed into a UNION/AnyVal element slot below produces a FRESH
            // 16-byte `TaggedVal*` shell (`box_value`). `MakeArray`'s tagged push raw-COPIES that
            // shell's 16 bytes into the array slot (a MOVE of the value) and the array owns the
            // copy — but the SOURCE shell is then an orphan: its inner payload's ownership lives in
            // the array's copy (heap inner) or in the copied scalar bytes (scalar inner), so the
            // shell must be reclaimed or it leaks every element. This mirrors the `push()` / `for`
            // shell-reclaim convention (`free_arg_box_shells` / `FreeBoxShellIfDistinct`); without
            // it a `[t, i]: AnyVal[]` (RAPTOR's `setTrip` `[trip, start, end]` kConnections row, and
            // even a plain `[1, 2]: AnyVal[]`) leaks one shell per boxed element per build. Collect the
            // freshly-boxed element shells and shell-free them AFTER the array is built (the 16 bytes
            // are already copied in). Shell-only is correct for every inner kind: a scalar box's
            // value is in the copied bytes; a heap box wraps a pointer the array copy / raw value
            // owns — `lin_tagged_free_box` never touches the inner. Cached-box / null safe.
            let mut fresh_box_shells: Vec<Temp> = Vec::new();
            let lowered: Vec<Temp> = elements
                .iter()
                .enumerate()
                .map(|(i, e)| {
                    let position = match ty {
                        Type::FixedArray(positions) if spreads.is_empty() => positions.get(i),
                        _ => None,
                    };
                    let entered = match ty {
                        Type::Array(element) => literal_entering_slot(e, element),
                        _ => position.and_then(|slot| entering_slot(e, slot)),
                    };
                    let e = entered.as_ref().unwrap_or(e);
                    if sealed_arr {
                        // Direct sealed-struct construction when the element is a literal; else
                        // lower + project into the sealed element representation.
                        let t = lower_value_into_slot(e, &elem_ty, builder, ctx);
                        return t;
                    }
                    let element = match ty {
                        Type::Array(element) => Some(element.as_ref()),
                        _ => position,
                    };
                    let (t, ety) = super::coerce::lower_member(e, element, builder, ctx);
                    let slot = match ty {
                        Type::Array(element) if crate::map_copy::sum_relayout(&ety, element) => Some(element.as_ref()),
                        _ => position,
                    };
                    // A value is converted once: what follows sees the type the copy has.
                    let (t, ety) = match slot {
                        Some(slot) => {
                            let copy = super::coerce::copy_map_record(t, &ety, slot, builder);
                            if copy == t { (t, ety) } else { (copy, slot.clone()) }
                        }
                        None => (t, ety),
                    };
                    // A SEALED-record element coerced into a BOXED `LinObject` element (the heap-field
                    // `Trip[]` branch: `elem_ty` is the unsealed Object form) is MATERIALIZED by
                    // `coerce_to_slot_type`'s Coerce — `compile_ir_coerce` builds a FRESH `LinObject`,
                    // retaining the struct's HEAP FIELDS into it, and leaves the source struct fully
                    // INDEPENDENT (its pointer never enters the array; the array owns the fresh box).
                    // So the container-insert ownership rule must NOT fire: a container-insert
                    // Retain on the source struct has no balancing release (the array releases the
                    // fresh box, never the struct), so it leaks the whole struct — and with it the
                    // `id` String / `stops` array it recursively owns — every iteration (the
                    // `val t: Trip = mk(i); val arr: Trip[] = [t]` per-iteration leak, ASan-confirmed).
                    // D3b: a wider unsealed Object element projected into a NARROWER unsealed Object
                    // array slot — build a fresh copy carrying only the slot fields, severing sharing
                    // across the insertion boundary. The original `t` keeps its own +1 (released at
                    // scope exit). The fresh projected copy (RC=1 from codegen) is transferred
                    // directly into the array — NO additional retain is needed (it's a Move).
                    // This replaces the element before the container insert, which the original `t`
                    // does not take part in (it's not going into the array).
                    let tuple_sum = matches!(ty, Type::FixedArray(_)) && is_union_ty(&elem_ty) && Type::sum_type_or_null(&ety);
                    let (t, ety, d3b_projected) = if !tuple_sum && anon_object_slot_repr_differs(&ety, &elem_ty) {
                        let proj = builder.alloc_temp(elem_ty.clone());
                        builder.emit(Instruction::Coerce {
                            dst: proj,
                            src: t,
                            from_ty: ety.clone(),
                            to_ty: elem_ty.clone(),
                        });
                        // `proj` is fresh (RC=1); the array's MakeArray takes sole ownership.
                        // Do NOT register for scope-exit (it's transferred into the array).
                        // No container-insert retain (d3b_projected skips it below).
                        (proj, elem_ty.clone(), true)
                    } else {
                        (t, ety, false)
                    };
                    // The source struct keeps its own scope-exit release; only the FRESH box transfers
                    // into the array (a MOVE, balanced by the array's recursive element release). When
                    // the element instead FLOWS (shares its pointer) into the array — every non-sealed
                    // heap element, incl. a String/Array boxed to a union TaggedVal that wraps the same
                    // pointer — the container-insert retain is still required, so this is gated tightly
                    // on the sealed→boxed materialize and everything else stays byte-identical.
                    // A `Named` element slot (a recursive record `N[]` whose element type stays an
                    // unresolved reference) performs NO materialization: the sealed pointer itself is
                    // pushed raw (TAG_RECORD) and the array must own a +1 of it, so the container-insert
                    // rule must still fire (#165: skipping it left the array holding a pointer the
                    // scope-exit release then freed → double free on array drop).
                    // A plain `*SumNode` element boxed into a union / AnyVal element slot is
                    // likewise MATERIALIZED (a fresh `TAG_MAP` copy): the node keeps its own
                    // registration (a fresh call result leaked one tree per literal before).
                    let materializes_fresh_box = (is_sealed_scalar_repr(&ety)
                        && !is_sealed_scalar_repr(&elem_ty)
                        // A `T | Null` slot takes the raw struct pointer (`push_raw_nullable_record`,
                        // no materialization), so the array needs its own +1 like any raw element.
                        && !is_nullable_sealed_record(&elem_ty)
                        && !matches!(elem_ty, Type::Named(_)))
                        || (is_nullable_sum(&ety) && !is_nullable_sum(&elem_ty))
                        // A raw nullable record (`Row | Null`) boxed into a union/AnyVal element slot is a
                        // FRESH +1 `TAG_RECORD` box over a RETAINED struct (`box_nullable_record`): the
                        // array takes that reference by move, so no extra container-insert retain
                        // (#273: `pairwise`'s `[prev, item]` leaked one struct per pair).
                        || is_fresh_nr_box(&ety, &elem_ty)
                        || (crate::repr::sum_type_eligible(&ety)
                            && !crate::repr::sum_type_eligible(&elem_ty)
                            && !is_nullable_sum(&elem_ty)
                            && !matches!(elem_ty, Type::Named(_)));
                    // D3b-projected element is already fresh (RC=1) — no container-insert retain;
                    // the MakeArray takes sole ownership as-is.
                    // A FRESH opaque-handle element (`Promise`/`Shared`/`Stream`/`Opaque` call result) is
                    // MOVED into the array: the push raw-copies its 16-byte box and the array owns the
                    // inner reference, so the now-unregistered SOURCE shell is an orphan — reclaim it
                    // (shell-only) after the array is built, or it leaks one box per element (#170).
                    let fresh_handle_shell = matches!(ety, Type::Promise(_) | Type::Shared(_) | Type::Stream(_) | Type::Opaque(..))
                        && is_union_ty(&elem_ty)
                        && expr_is_fresh_alloc(e);
                    if fresh_handle_shell {
                        fresh_box_shells.push(t);
                    }
                    if !materializes_fresh_box && !d3b_projected {
                        // The array owns a reference to each heap element (lin_array_release
                        // recursively releases them when the array is freed) — apply the standard
                        // container-insert ownership rule on the RAW value before boxing/coercing.
                        // `lin_array_push_tagged` raw-copies the element's TaggedVal struct without
                        // retaining its inner (a MOVE), so a union element is CONSUMED here too —
                        // pass `op_consumes_union = true` so a fresh union element is unregistered.
                    }
                    let boxed = if tuple_sum {
                        super::coerce::box_sum_for_slot(t, builder)
                    } else {
                        coerce_to_slot_type(t, &ety, &elem_ty, builder)
                    };
                    // A CONCRETE element boxed into a UNION/AnyVal element slot just produced a FRESH
                    // `TaggedVal*` shell (`box_value`, incl. the sealed→union materialize), distinct
                    // from `t`. The push raw-copies its 16 bytes into the array slot, orphaning the
                    // source shell — schedule it for a shell-free after the array is built. (A union
                    // ELEMENT, `is_union_ty(ety)`, FLOWS its existing box into the array by copy with
                    // no new shell; a concrete NON-union element slot — flat/sealed array, String[],
                    // Int32[] — never routes through a TaggedVal box here. Both excluded, so those
                    // paths stay byte-identical.)
                    // A `*SumNode` element (a union TYPE, but not a box) is MATERIALIZED to a fresh box
                    // here too, whose shell is likewise orphaned by the raw copy.
                    if is_union_ty(&elem_ty)
                        && (!is_union_ty(&ety) || crate::repr::sum_type_eligible(&ety))
                        && boxed != t
                    {
                        fresh_box_shells.push(boxed);
                    }
                    // A FRESH boxed-union element (a call result) is likewise MOVED in by the raw copy:
                    // the array owns the payload now, and the source box is an unregistered orphan shell
                    // (one leaked per element of `[mk(), mk()]: AnyVal[]`; found by the exact ownership
                    // verifier, the test-suite `[toBe(..), ..]` shape).
                    if boxed == t
                        && !fresh_handle_shell
                        && expr_is_fresh_alloc(e)
                        && is_tagged_box_ty(&ety)
                        && is_tagged_box_ty(&elem_ty)
                    {
                        fresh_box_shells.push(t);
                    }
                    boxed
                })
                .collect();
            // Lower each spread array expression, preserving insertion position.
            // Each spread is borrowed (the original array stays live after the literal);
            // codegen calls the appropriate concat function.
            // The spread temp is owned by the container-insert rule: we do NOT transfer it into
            // the array (the concat call retains elements, not the src array pointer itself).
            let lowered_spreads: Vec<(usize, Temp)> = spreads
                .iter()
                .map(|(pos, spread_expr)| {
                    let t = lower_expr(spread_expr, builder, ctx);
                    let t = super::coerce::copy_map_record(t, &spread_expr.ty(), ty, builder);
                    (*pos, t)
                })
                .collect();
            let dst = builder.alloc_temp(ty.clone());
            builder.emit(Instruction::MakeArray {
                dst,
                elements: lowered,
                spreads: lowered_spreads,
                elem_ty,
            });
            dst
        }

        TypedExpr::Index { object, key, result_type, .. } => {
            if let Some(found) = super::zip::lower_key_at(object, key, result_type, builder, ctx) {
                return found;
            }
            // A recursive sum's child read off a node narrowed to one variant is typed by the alias reference
            // (`Named`); the value is the sum's node, so give the read the sum's own type.
            let resolved_sum_result = match result_type {
                Type::Named(n) => Type::unique_sum_alias_body(n),
                _ => None,
            };
            let result_type = resolved_sum_result.as_ref().unwrap_or(result_type);
            if let Some(stored) = narrowed_union_elem_read(object, result_type) {
                let read = TypedExpr::Index { object: object.clone(), key: key.clone(), result_type: stored.clone(), span: expr.span() };
                return lower_expr(&convert_read(read, stored, result_type), builder, ctx);
            }
            if let Some(stored) = narrowed_union_map_read(object, result_type) {
                // Bound before it is converted, so that the reference the read gives is released.
                let (slot, span) = (ctx.fresh_slot(), expr.span());
                let read = TypedExpr::Index { object: object.clone(), key: key.clone(), result_type: stored.clone(), span };
                let bind = TypedStmt::Val { slot, name: None, value: read, ty: stored.clone(), annotated: false, span };
                let narrowed = convert_read(TypedExpr::LocalGet { slot, ty: stored.clone(), span }, stored, result_type);
                let block = TypedExpr::Block { stmts: vec![bind], expr: Box::new(narrowed), ty: result_type.clone(), span };
                return lower_expr(&block, builder, ctx);
            }
            if let TypedExpr::StringLit(name, _, _) = key.as_ref() {
                if let Some(stored) = differently_typed_record_field(object, name, result_type) {
                    let read = TypedExpr::Index { object: object.clone(), key: key.clone(), result_type: stored.clone(), span: expr.span() };
                    return lower_expr(&convert_read(read, stored, result_type), builder, ctx);
                }
            }
            let mut obj_ty = object.ty();
            // A bare `Named` recursive-record reference (an element narrowed off a `(N | Null)[]`
            // field, `x => x is Null || x["s"] != "k2"`) is the record's raw struct pointer, the same
            // representation as the record (`conv::boundary`): read it at the record's layout, not
            // as a map (#714).
            if let Type::Named(n) = &obj_ty {
                if let Some(fields) = Type::named_record_fields(n) {
                    let resolved = Type::Object { fields: fields.into(), sealed: true, name: Some(n.clone()) };
                    if is_sealed_scalar_repr(&resolved) {
                        obj_ty = resolved;
                    }
                }
            }
            let key_ty = key.ty();
            // FUSED `arr[i]["field"]` over a sealed-record array (Stage 3): same constant-offset
            // scalar load as `arr[i].field`. `object` is an Index of the array; `key` is a literal.
            if let TypedExpr::StringLit(name, _, _) = key.as_ref() {
                // PATH-1: `p["field"]` where `p` is a borrowed packed-element view → const-offset load.
                if let Some(t) = try_lower_packed_elem_field(object, name, result_type, builder, ctx) {
                    return t;
                }
                if let Some(t) = try_lower_sealed_array_field(object, name, result_type, builder, ctx) {
                    return t;
                }
                // FUSED `arr[i]["field"]` over a BOXED `Object[]` of a sealed record (the `Token[]`
                // shape): one borrowed `lin_object_get` instead of materializing the whole element.
                if let Some(t) = try_lower_boxed_array_field(object, name, result_type, builder, ctx) {
                    return t;
                }
            }
            // UNBOXED SUM TYPE (Stage 2/3 — narrow-then-fieldget direct read): a `node["field"]`
            // whose scrutinee is physically a `SumNode` (the slot's STORED type is the sum type —
            // a `match node is Variant => node["field"]` arm, where `obj_ty` here is the NARROWED
            // variant). The default lowering of `node` (a `LocalGet` of the sum slot) emits a
            // union→variant Coerce that MATERIALIZES the node into a fresh boxed/sealed record
            // (`lin_sealed_alloc` + copy payload + read + release) just to read one field already at a
            // constant SumNode payload offset — the `is Num => node["value"]` interp hot-path waste
            // (1.11M throwaway sealed allocs). Read the field DIRECTLY off the raw `*SumNode` instead,
            // bypassing that Coerce. Done for:
            //   - a RECURSIVE CHILD field (`*SumNode` slot): a const-offset borrowed pointer load (the
            //     chained `evalNode(node["left"])` fast path; result repr Packed(SumNode) so the
            //     recursion re-enters the tag switch). The variant carrying a recursive child is NOT
            //     `is_sealed_scalar_repr`, so this is the only path for it.
            //   - a NON-RC SCALAR field (numeric / Bool): a const-offset value load (no alloc, no RC).
            //   - a HEAP field (String/Array/nested-sealed, Stage 3): a const-offset BORROWED pointer
            //     load + Retain (the node owns the interior pointer; the Retain hands the caller an
            //     independent +1 that the owning model releases at scope exit). This eliminates the
            //     `lin_sealed_alloc` + `lin_object_get` round-trip for heap-field SumNodes.
            //
            // The emitted FieldGet carries the SUM type as `obj_ty` (not the narrowed variant), so the
            // Stage-2 verify oracle's `sealed_fields(obj_ty)` is `None` and AGREES with the operand's
            // `Packed(SumNode)` repr — it would otherwise assert "old predicate says Packed(struct),
            // repr says Packed(SumNode)" (the documented trap). Codegen's `compile_ir_field_get`
            // dispatches on that repr (`sumnode_field_get_by_name`), reading by const offset.
            if let TypedExpr::StringLit(name, _, _) = key.as_ref() {
                let recursive_child = sum_recursive_child_field_ty(&obj_ty, name).is_some();
                // Heap-field SumNode Stage 3: `scalar_nonrc` (the fast path for non-RC payload
                // fields) requires that the scrutinee's static `obj_ty` is an OBJECT (a narrowed
                // match-arm variant), NOT the full Union. When `obj_ty` is the whole Union (e.g.
                // `r["type"]` without variant narrowing), the payload offset is variant-dependent
                // and `sumnode_field_get_by_name` only handles recursive children — non-recursive
                // payload reads from an un-narrowed union fall through to the general `Index` path
                // (which materializes the SumNode, then calls `lin_object_get`). Without this guard,
                // discriminant-field reads (`r["type"] == "success"`) on a newly-SumNode-eligible
                // union returned null (discriminant is excluded from the payload map).
                let scalar_nonrc = !is_rc_type(result_type) && matches!(obj_ty, Type::Object { .. });
                // Heap-field SumNode Stage 3: an RC heap field (String/Array) in a heap-field SumNode
                // can be read directly with a Retain (same discipline as sealed record heap field reads).
                // Detect: the scrutinee's stored sum type is now sum-eligible (gate widened), AND the
                // result type is an RC heap type (String/Array). We emit FieldGet; `rc_insert` adds the Retain.
                let heap_field_in_sumnode = is_rc_type(result_type)
                    && !recursive_child
                    && {
                        // Only when the scrutinee is actually a sum-type slot (not a sealed record that
                        // happens to contain a heap field).
                        matches!(obj_ty, Type::Object { .. })
                            && is_sum_scrutinee_slot(object, builder, ctx)
                    };
                if recursive_child || scalar_nonrc || heap_field_in_sumnode {
                    if let Some((obj_temp, sum_ty)) = lower_sum_scrutinee_raw(object, builder, ctx) {
                        // Result type: the child sum type for a recursive child (so it seeds
                        // Packed(SumNode) and the recursion re-enters the tag switch), else the field's
                        // declared `result_type` (a flat scalar or heap ptr).
                        let child_sum_ty = sum_recursive_child_field_ty(&obj_ty, name);
                        let is_recursive = child_sum_ty.is_some();
                        let res_ty = child_sum_ty.unwrap_or_else(|| result_type.clone());
                        let dst = builder.alloc_temp(res_ty.clone());
                        // Pass the NARROWED variant type as `obj_ty` for ALL non-recursive SumNode
                        // direct reads (scalars and heap fields). This lets codegen look up the
                        // correct variant-specific payload offset rather than scanning all variants
                        // with sumnode_field_get_by_name (which gives the wrong offset when the same
                        // field name appears in multiple variants at different positions — e.g. a
                        // shared trailing scalar after a heap-field slot that shifts its position).
                        // The oracle allows a sealed obj_ty + Packed(SumNode) repr (updated at the
                        // two FieldGet oracle sites in repr.rs). For recursive-child fields, use
                        // sum_ty so codegen recognizes the field as a *SumNode child.
                        let field_obj_ty = if is_recursive { sum_ty } else { obj_ty.clone() };
                        builder.emit(Instruction::FieldGet {
                            dst,
                            object: obj_temp,
                            field: name.clone(),
                            obj_ty: field_obj_ty,
                            result_ty: res_ty.clone(),
                        });
                        if heap_field_in_sumnode {
                            // Heap field: the FieldGet yields a BORROWED interior pointer; Retain to
                            // give the caller an independent owned +1. The descriptor drop walk releases
                            // the node's copy; the Retain here gives the consumer its own reference.
                        }
                        // Recursive-child: BORROWED interior *SumNode — no retain (parent owns it via
                        // KIND_SUMNODE drop walk). Scalar: value type — no RC. Neither needs an owned ref.
                        return dst;
                    }
                }
            }
            // PERFORMANCE.md § Nullable record fields in sums (issue #87 stage 3): any other `x["field"]` whose receiver is physically a
            // `*SumNode` / nullable `*SumNode` (an un-narrowed sum or `S | Null`, a narrowed global
            // or sub-union read) reads the field straight off the node — a tag switch over the
            // variants that carry it — instead of materializing the whole subtree into a map.
            if let TypedExpr::StringLit(name, _, _) = key.as_ref() {
                if let Some(t) = try_lower_sum_field_read(object, name, result_type, builder, ctx) {
                    return t;
                }
                if let Some(t) = try_lower_sum_disc_read(object, name, result_type, builder, ctx) {
                    return t;
                }
            }
            // NULLABLE SEALED RECORD + string-literal key: `(T | Null)["field"]`.
            //
            // Physical repr is a raw `*T` or null pointer (NullableRecord) ONLY when the producer
            // expression is a {String:T} Map index (lin_map_get → raw ptr) or a local variable/
            // parameter with NullableRecord type (type-seeded Packed(NullableRecord)). A general
            // lin_object_get on an unsealed Object returns a TaggedVal* (boxed union), NOT a raw
            // pointer — that case must fall through to the existing lin_map_get path. (Exception, #371: an unsealed
            // Object FIELD whose type is `R | Null` is projected by codegen into the raw nullable struct, so a read of it
            // IS a raw pointer; `is_raw_nullable_ptr_expr` knows.)
            //
            // The union tag-dispatch in compile_ir_index reads the first byte as a tag — but for
            // a raw NullableRecord pointer the first byte is the sealed struct's refcount, NOT a
            // TaggedVal tag → always falls to null (correctness bug). Fix: emit a null-guarded
            // offset FieldGet for the raw-pointer cases only.
            //
            // Only when key is a StringLit (compile-time-known field name). A dynamic key on a
            // NullableRecord falls through to the general Index path (materialize → map_get).
            if let Some(inner_fields) = crate::repr::nullable_sealed_record(&obj_ty) {
                if is_raw_nullable_ptr_expr(object) {
                if let TypedExpr::StringLit(name, _, _) = key.as_ref() {
                    let present = inner_fields.contains_key(name.as_str());
                    let obj_temp = lower_expr(object, builder, ctx);
                    if !present {
                        // Side effects already run; absent field → Null.
                        return builder.const_temp(Const::Null);
                    }
                    let field_ty = inner_fields.get(name.as_str()).cloned().unwrap_or(Type::Null);
                    // The inner (non-Null) sealed record type for FieldGet's obj_ty.
                    let inner_ty = match &obj_ty {
                        Type::Union(vs) => vs.iter()
                            .find(|v| !matches!(v, Type::Null))
                            .cloned()
                            .unwrap_or_else(|| obj_ty.clone()),
                        _ => obj_ty.clone(),
                    };
                    // Emit a null check: is obj_temp == null?
                    let null_c = builder.const_temp(Const::Null);
                    let is_null_t = builder.alloc_temp(Type::Bool);
                    builder.emit(Instruction::Binary {
                        dst: is_null_t,
                        op: BinOp::Eq,
                        lhs: obj_temp,
                        rhs: null_c,
                        operand_ty: obj_ty.clone(),
                        ty: Type::Bool,
                    });
                    let null_bb = builder.alloc_block("nr_fld_null");
                    let hit_bb = builder.alloc_block("nr_fld_hit");
                    let merge_bb = builder.alloc_block("nr_fld_mrg");
                    builder.terminate(Terminator::CondJump {
                        cond: is_null_t,
                        then_block: null_bb,
                        else_block: hit_bb,
                    });
                    let result_dst = builder.alloc_temp(result_type.clone());
                    let mut incomings: Vec<(Temp, BlockId)> = Vec::new();

                    // Null branch: field of a null record is Null.
                    builder.switch_to(null_bb);
                    let null_val = builder.const_temp(Const::Null);
                    let null_out = coerce_if_branch(null_val, &Type::Null, result_type, builder);
                    incomings.push((null_out, builder.current_block));
                    builder.terminate(Terminator::Jump(merge_bb));

                    // Hit branch: obj_temp is non-null; read field by constant offset.
                    builder.switch_to(hit_bb);
                    // Read at the concrete field type first so codegen uses the precise offset.
                    let field_dst = builder.alloc_temp(field_ty.clone());
                    builder.emit(Instruction::FieldGet {
                        dst: field_dst,
                        object: obj_temp,
                        field: name.clone(),
                        obj_ty: inner_ty,
                        result_ty: field_ty.clone(),
                    });
                    // coerce_if_branch handles boxing (e.g. Int32 → Int32|Null via lin_box_int32)
                    // and transfers ownership across the scope boundary correctly, mirroring lower_if.
                    let hit_out = coerce_if_branch(field_dst, &field_ty, result_type, builder);
                    incomings.push((hit_out, builder.current_block));
                    builder.terminate(Terminator::Jump(merge_bb));

                    // Merge: phi the two results.
                    builder.switch_to(merge_bb);
                    builder.emit(Instruction::Phi {
                        dst: result_dst,
                        ty: result_type.clone(),
                        incomings,
                    });
                    return result_dst;
                }
                } // closes is_raw_nullable_ptr_expr
            }
            // Sealed scalar record + a compile-time-known string key `x["f"]` → constant-offset
            // FieldGet (same as `x.f`). Routes to the unboxed load path rather than the dynamic
            // `lin_object_get` Index path.
            //
            // A sealed record has EXACTLY its declared fields (extras are stripped on assignment),
            // so a key that is NOT one of those fields is STATICALLY ABSENT. The checker only WARNS
            // about it (typing the access as `Null`), so we must not assume presence: emitting an
            // unboxed `FieldGet` for an absent field would assert in `sealed_field_layout` (codegen
            // panic). Instead follow the safe-access rule (§6.1: missing object key → Null): produce
            // a `Null` constant, lowering `object` first so any side effects still run. This mirrors
            // the boxed-object missing-key → Null path that `lin_object_get` already takes.
            if is_sealed_scalar_repr(&obj_ty) {
                if let TypedExpr::StringLit(name, _, _) = key.as_ref() {
                    let present = matches!(&obj_ty,
                        Type::Object { fields, .. } if fields.contains_key(name));
                    if !present {
                        let _ = lower_expr(object, builder, ctx);
                        return builder.const_temp(Const::Null);
                    }
                    // An entry-module `val` record (#298) is borrowed through its wrapper: this read
                    // only goes through it and the entry's global outlives the read.
                    let obj_temp = match object.as_ref() {
                        TypedExpr::LocalGet { slot, .. } if ctx.import_val_borrowed.contains(slot) => {
                            lower_container_base_borrowed(object, builder, ctx)
                                .unwrap_or_else(|| lower_expr(object, builder, ctx))
                        }
                        _ => lower_expr(object, builder, ctx),
                    };
                    let field_is_tagged = matches!(&obj_ty, Type::Object { fields, .. }
                        if fields.get(name).is_some_and(|t| t.is_sealed_tagged_field()));
                    // An anon-layout specialisation narrows the record's field (`String`) under a read whose declared
                    // result is a union (`String | Null`): read the field at its own type, then coerce (#577).
                    if !field_is_tagged && is_union_ty(result_type) {
                        if let Type::Object { fields, .. } = &obj_ty {
                            if let Some(fty) = fields.get(name).filter(|t| !is_union_ty(t) && *t != result_type) {
                                let fty = fty.clone();
                                let raw = builder.alloc_temp(fty.clone());
                                builder.emit(Instruction::FieldGet {
                                    dst: raw,
                                    object: obj_temp,
                                    field: name.clone(),
                                    obj_ty: obj_ty.clone(),
                                    result_ty: fty.clone(),
                                });
                                let dst = builder.alloc_temp(result_type.clone());
                                builder.emit(Instruction::Coerce { dst, src: raw, from_ty: fty, to_ty: result_type.clone() });
                                return dst;
                            }
                        }
                    }
                    let dst = builder.alloc_temp(result_type.clone());
                    builder.emit(Instruction::FieldGet {
                        dst,
                        object: obj_temp,
                        field: name.clone(),
                        obj_ty,
                        result_ty: result_type.clone(),
                    });
                    // Stage 7 / D2: a TAGGED slot read is a BORROWED interior `TaggedVal*` (or a value
                    // unboxed out of it), exactly like a `lin_map_get` of the same field was: take
                    // the owning read the type implies (CloneBox / Retain / nothing).
                    if field_is_tagged {
                        return dst;
                    }
                    if is_rc_type(result_type) {
                    } else if result_type.is_pure_int_lit_union() {
                        // A pure-IntLit-union sealed field is read as i32 and BOXED to a fresh
                        // +1 TaggedVal*(TAG_INT32) by codegen. Register it owned so the scope-exit
                        // release (lin_tagged_release) is emitted. No Retain: the box is fresh.
                    }
                    return dst;
                }
            }
            // Borrow the container if it is a bare `LocalGet` of a concrete-RC array/object: the
            // element read does not need an owning reference, so skip the retain/release pair the
            // owning load would emit (the dominant cost of tight index loops over a var array).
            // Falls back to the owning `lower_expr` for any container that doesn't qualify.
            //
            // Lower the KEY FIRST, then the borrowed base: a borrowed base is a bare load with no
            // owning reference, so the base load must be the LAST thing before the `Index` — were
            // the key evaluation to reassign the container global (`arr[mutate()]`), an
            // already-loaded borrowed base would dangle. Evaluating the key first makes the borrow
            // load strictly dominate the read. (The owning fallback keeps the original
            // base-then-key order; its retain makes ordering immaterial.)
            // A read through `{ K: V } | Null` takes the map out of its box and then is a read of that
            // map, which borrows the value: the union read hands back a copy of it in a box of its own.
            let narrowed_map = map_behind_null(&obj_ty, &key_ty, result_type);
            let (obj_temp, key_temp) = match lower_container_base_borrowed_check(object, ctx) {
                _ if narrowed_map.is_some() => {
                    let (held, key_temp) =
                        if matches!(object.as_ref(), TypedExpr::LocalGet { .. }) && !may_assign_a_var(key, ctx) {
                            let key_temp = lower_expr(key, builder, ctx);
                            (lower_var_box_borrowed(object, builder, ctx).0, key_temp)
                        } else {
                            let held = lower_expr(object, builder, ctx);
                            (held, lower_expr(key, builder, ctx))
                        };
                    let map_ty = narrowed_map.clone().unwrap_or_else(|| obj_ty.clone());
                    let map = builder.alloc_temp(map_ty.clone());
                    builder.emit(Instruction::Call {
                        dst: map,
                        callee: CallTarget::Named("lin_map_or_null".to_string()),
                        args: vec![held],
                        ret_ty: map_ty.clone(),
                    });
                    obj_ty = map_ty;
                    (map, key_temp)
                }
                true => {
                    let key_temp = lower_expr(key, builder, ctx);
                    let obj_temp = lower_container_base_borrowed(object, builder, ctx)
                        .unwrap_or_else(|| lower_expr(object, builder, ctx));
                    (obj_temp, key_temp)
                }
                false => {
                    let obj_temp = lower_expr(object, builder, ctx);
                    let key_temp = lower_expr(key, builder, ctx);
                    (obj_temp, key_temp)
                }
            };
            let dst = builder.alloc_temp(result_type.clone());
            let obj_ty_is_sealed = is_sealed_scalar_repr(&obj_ty);
            let recv_is_map = index_receiver_is_map(&obj_ty);
            let obj_ty_for_nr = obj_ty.clone();
            let key_ty_for_open = key_ty.clone();
            // #224: a `(T | Null)["field"]` whose receiver is a BOXED value (a union / sum read such as
            // `e["meta"]`, not a raw nullable struct pointer — those took the `nr_fld_*` offset path
            // above) goes through codegen's tag-dispatch union read, which hands back a +1 BOX on every
            // arm exactly like `union_str_key_owned`. `is_union_ty` is false for the nullable record, so
            // the receiver fell through to `Borrow`: the result got a second `CloneBox` (leaking the
            // original box) and a nullable-record result was never released at all.
            let boxed_nr_recv = is_nullable_sealed_record(&obj_ty)
                && matches!(key.as_ref(), TypedExpr::StringLit(..))
                && matches!(key_ty, Type::Str | Type::StrLit(_))
                && !is_raw_nullable_ptr_expr(object);
            // A runtime string key on a nullable sealed record (raw or boxed): codegen hands back a fresh +1 box on
            // every path (the packed record is materialised, the entry cloned; a boxed one tag-dispatches) (#568).
            let nr_runtime_key = is_nullable_sealed_record(&obj_ty)
                && !matches!(key.as_ref(), TypedExpr::StringLit(..))
                && matches!(key_ty, Type::Str | Type::StrLit(_));
            // A packed record read out of a typed map is PROJECTED from the stored slot into a fresh struct (#544).
            let map_sealed_read = matches!(obj_ty, Type::Map { .. })
                && is_sealed_scalar_repr(result_type)
                && !is_union_ty(result_type);
            let result_is_fresh_owned = boxed_nr_recv
                || nr_runtime_key
                || map_sealed_read
                || crate::rc_exact::open_object_sealed_read(&obj_ty, &key_ty, result_type)
                || crate::rc_exact::open_record_slot_read(&obj_ty, result_type)
                || matches!(
                crate::ownership_verify::index_result_convention(&obj_ty, &key_ty),
                crate::ir::Convention::Own
            );
            // PERFORMANCE.md § Nullable sums `(S | Null)[k]`: codegen boxes the node (a fresh materialized map), reads
            // the key, CLONES the slot and finishes the owned box into `result_type`
            // (`finish_owned_box_result`, which already retains a heap result). The result is a
            // fresh +1 on every path — no CloneBox / Retain of its own (each leaked one box).
            let ns_receiver = is_nullable_sum(&obj_ty);
            // `[]` is positive-only (spec §7.1): `arr[-1]` traps as OOB on every array. Use
            // `.at(arr, -1)` from std/array for negative/safe access.
            let nonneg = builder.nonneg_range_ivs.contains(&key_temp)
                || crate::bounds_elide::is_flat_scalar_array_ty(&obj_ty);
            builder.emit(Instruction::Index {
                dst,
                object: obj_temp,
                key: key_temp,
                obj_ty,
                key_ty,
                result_ty: result_type.clone(),
                nonneg,
                proven_inbounds: false,
            });
            // A sealed record indexed by a NON-LITERAL key: codegen reads the field by name and hands
            // back an owned value of the result type, so `dst` needs no `CloneBox` or `Retain`.
            if obj_ty_is_sealed {
                return dst;
            }
            // A projection has VALUE (snapshot) semantics (ADR: projection is a value, not a
            // live view). It must materialize an OWNED, container-independent value so the
            // binding survives the container being mutated/grown/freed.
            //
            // - Concrete heap result (`is_rc_type`, e.g. `Object[]`): the slot holds a stable
            //   array/object/string POINTER. Dup it (retain + register owned); the binding now
            //   holds the stable header, not the (movable) slot address.
            // - Union/AnyVal result: `lin_object_get` / `lin_array_get` return an INTERIOR pointer
            //   into the container's entries/data buffer — that buffer MOVES when the container
            //   grows (object inline→heap migration, array realloc), so holding the interior
            //   pointer is a use-after-free. Relocate the value off the slot immediately:
            //   `CloneBox` (→ `lin_tagged_clone`) reads the slot's tag+payload into a FRESH owned
            //   box and retains the inner heap payload, so the binding holds an independent,
            //   stable box. Register it owned so the matching scope-exit / reassignment release
            //   is balanced (cached scalar boxes are returned as-is by lin_tagged_clone and
            //   no-op on release, so no needless alloc on the scalar fast path).
            // UNBOXED SUM TYPE (Stage 3): an `obj[k]` / `arr[i]` whose RESULT is a sum type is
            // PROJECTED back into a FRESH +1 `*SumNode` by codegen — the object/AnyVal arm
            // (`unbox_tagged_val_to_type` → `sumnode_project_from_boxed`, boxing.rs:474) and the
            // array arm (data.rs:422) both `lin_sumnode_alloc` a brand-new, container-independent
            // node (a deep snapshot, NOT a borrowed interior pointer). So `dst` is ALREADY owned and
            // stable. The generic union `CloneBox` below would emit `lin_tagged_clone` on the raw
            // node (wrong op for a SumNode) OR — once the repr seed routes it to the SumNode guard —
            // a spurious `lin_rc_retain` that, against the single scope-exit `lin_sumnode_release`,
            // leaks one node per evaluation. Register it owned directly, skipping the clone — exactly
            // like the `result_is_fresh_owned` array-box case below. (This is the same
            // fresh-owned-projection class as the sealed-struct arm further down.)
            // PERFORMANCE.md § Nullable sums: an `S | Null` result is likewise a FRESH +1 node (or null) on every codegen
            // path (`unbox_tagged_val_to_type` / `finish_owned_box_result` project it).
            if crate::repr::sum_type_eligible(result_type) || is_nullable_sum(result_type) {
                return dst;
            }
            if ns_receiver && (is_union_ty(result_type) || is_rc_type(result_type)) {
                return dst;
            }
            // #265: a sealed-record-ARRAY field read off a map-backed (boxed) object: codegen returns an
            // OWNED +1 packed array (retained slot buffer, or a fresh repack of a tagged `fromJson`
            // array) and never mutates the slot, so register it owned without a second retain.
            if boxed_obj_sealed_array_read(&obj_ty_for_nr, key.as_ref(), result_type) {
                return dst;
            }
            if is_union_ty(result_type) {
                // Array path: `dst` is ALREADY a fresh, fully-owned +1 box from
                // `lin_array_get_tagged` (it allocated a standalone TaggedVal — for a flat array
                // it boxes the scalar, for a tagged array it copies the element box). It is NOT a
                // borrowed interior pointer, so cloning it again would leak the original box every
                // evaluation. Register it owned directly (mirrors the sealed-by-dynamic-key fresh
                // box above). The object/map path falls through to the borrowed-interior CloneBox.
                if result_is_fresh_owned {
                    return dst;
                }
                let owned = builder.alloc_temp(result_type.clone());
                builder.emit(Instruction::Copy { dst: owned, src: dst });
                return owned;
            }
            // Indexing a BOXED array (or any numeric-keyed container) whose ELEMENT is a sealed
            // scalar record: codegen reads the boxed element and PROJECTS it into a FRESH +1 sealed
            // struct (`unbox_tagged_val_to_type` → `sealed_project_from`, which retains the element's
            // heap fields into the new struct). The result is therefore ALREADY owned and
            // container-independent — exactly like the union `result_is_fresh_owned` box above.
            // The generic `is_rc_type` retain below would treat it as a borrowed interior value and
            // add a SECOND reference that is never released (only one scope-exit release is emitted),
            // leaking the struct (and its heap fields) once per evaluation — the dominant per-`ts[i]`
            // leak in a boxed `Trip[]` build/drop loop (ASan-confirmed). Register it owned directly,
            // skipping the spurious retain. (Gated on `result_is_fresh_owned` so a sealed value read
            // through a borrowed path — were one to reach here — still takes the retain.)
            if result_is_fresh_owned && is_sealed_scalar_repr(result_type) {
                return dst;
            }
            // `m[k]` over a typed Map (or a `Map | Null` union) whose value type is a nullable sealed
            // record (`T | Null`): codegen projects the borrowed slot into a FRESH +1 sealed struct
            // (null for a miss / stored null), so `dst` is already owned and container-independent.
            // Register it so the scope-exit release balances (otherwise one struct leaks per read).
            // A `(T | Null)[]` read is the same: codegen's array arm reads the owned element box and
            // PROJECTS it to the raw nullable struct (`finish_owned_box_result`), a fresh +1 (#187).
            let recv_is_array = matches!(&obj_ty_for_nr, Type::Array(_) | Type::FixedArray(_));
            let recv_is_open_obj = matches!(&obj_ty_for_nr, Type::Object { sealed: false, .. }) && crate::rc_exact::open_object_key_ty(&key_ty_for_open);
            // A string-keyed read of a UNION receiver (`person["addr"]` over `NP | Err`) is the same: the tag-dispatch union
            // read projects the field into a fresh +1 raw nullable struct on every arm (#384).
            let recv_is_union_str = crate::repr::union_nullable_record_read(&obj_ty_for_nr, &key_ty_for_open, result_type);
            if (is_nullable_sealed_record(result_type) && (recv_is_map || recv_is_array || recv_is_open_obj || recv_is_union_str))
                || (recv_is_array && crate::repr::is_named_nullable_union(result_type))
            {
                return dst;
            }
            // #338: an inner PACKED sealed-record array read out of a string-keyed MAP receiver (`m[k]` over
            // `{ String: Rec[] }`, exactly the codegen Map arm; other receivers keep the retain) is a FRESH +1 from codegen (`compile_ir_unbox_keep_packed` retains the slot's buffer;
            // `read_sealed_array_slot_owned` retains or rebuilds): the generic retain below was a second reference
            // that nothing released, leaking the array once per read (`m[k].push(x)` in RAPTOR's gtfs loader).
            if is_sealed_scalar_array(result_type) && matches!(&obj_ty_for_nr, Type::Map { key: mk, .. } if mk.is_string_ish()) {
                return dst;
            }
            // An open-object element read out of an array is unboxed into a FRESH +1 map
            // (`rc_exact::array_open_object_elem_read`): no retain of its own.
            if is_rc_type(result_type) && crate::rc_exact::array_open_object_elem_read(&obj_ty_for_nr, result_type) {
                return dst;
            }
            dst
        }

        TypedExpr::FieldGet { object, field, result_type, .. } => {
            if let Some(stored) = differently_typed_record_field(object, field, result_type) {
                let read = TypedExpr::FieldGet { object: object.clone(), field: field.clone(), result_type: stored.clone(), span: expr.span() };
                return lower_expr(&convert_read(read, stored, result_type), builder, ctx);
            }
            // PATH-1: `p.field` where `p` is a borrowed packed-element view → const-offset load.
            if let Some(t) = try_lower_packed_elem_field(object, field, result_type, builder, ctx) {
                return t;
            }
            // FUSED `arr[i].field` over a sealed-record array (Stage 3): a constant-offset scalar
            // load directly from the contiguous element, skipping the per-element struct
            // materialization the generic Index path would do.
            if let Some(t) = try_lower_sealed_array_field(object, field, result_type, builder, ctx) {
                return t;
            }
            // FUSED `arr[i].field` over a BOXED `Object[]` of a sealed record (the `Token[]` shape):
            // one borrowed `lin_object_get` instead of materializing the whole element.
            if let Some(t) = try_lower_boxed_array_field(object, field, result_type, builder, ctx) {
                return t;
            }
            let obj_ty = object.ty();
            let obj_ty_for_tagged = obj_ty.clone();
            let boxed_sarr_read = matches!(&obj_ty, Type::Object { .. })
                && Type::sealed_fields(&obj_ty).is_none()
                && Type::sealed_array_elem(result_type).is_some();
            // A field read of an entry-module `val` record (#298) borrows the record: it only reads
            // through it, and the entry's global outlives the read.
            let obj_temp = match object.as_ref() {
                TypedExpr::LocalGet { slot, .. } if ctx.import_val_borrowed.contains(slot) => {
                    lower_container_base_borrowed(object, builder, ctx)
                        .unwrap_or_else(|| lower_expr(object, builder, ctx))
                }
                _ => lower_expr(object, builder, ctx),
            };
            let dst = builder.alloc_temp(result_type.clone());
            builder.emit(Instruction::FieldGet {
                dst,
                object: obj_temp,
                field: field.clone(),
                obj_ty,
                result_ty: result_type.clone(),
            });
            if boxed_sarr_read {
                // Same +1 contract as the Index read (#265): codegen returns an owned packed array.
                return dst;
            }
            // Stage 7 / D2: a read of a TAGGED slot (`Int32 | Null`, `AnyVal`, a function, ...).
            if matches!(&obj_ty_for_tagged, Type::Object { fields, .. }
                if fields.get(field.as_str()).is_some_and(|t| t.is_sealed_tagged_field()))
            {
                return dst;
            }
            // Projection has VALUE (snapshot) semantics — materialize an owned value. See the
            // Index case above for the full rationale. A union/AnyVal field is an INTERIOR
            // `*TaggedVal` into the (movable) container storage, so relocate it into a fresh
            // owned box (`CloneBox` → `lin_tagged_clone`); a concrete heap field is a stable
            // pointer, dup it (retain); a scalar needs nothing (the owning-read trichotomy,
            // `owning_strategy`; `rc_insert` adds the clone or retain).
            dst
        }

        TypedExpr::StringInterp { parts, .. } => {
            lower_string_interp(parts, builder, ctx)
        }

        TypedExpr::Is { expr, pattern, .. } => {
            let val_ty = expr.ty();
            // CK.2: Before boxing (which allocates a TaggedVal* shell), check if the static
            // type already proves the `is T` check will always succeed. Lower `expr` for its
            // side-effects, then return `true` without allocating the transient box or emitting
            // the IsType instruction. Safe only when BOTH types are fully concrete (no
            // TypeVar/Named), so `is_compatible` is exact rather than permissive.
            // Object patterns and TypeCheckDeep are excluded (they do structural field checks,
            // not just tag checks, so we never elide them here).
            // A `TypeCheckDeep` against a map type IS elidable when the static type already is that
            // map type (`m is F` with `m: F`): the value conforms by construction, so don't walk it.
            // A literal pattern (`x is "r"`) tests a VALUE, which no static type proves (ADR-010).
            let elidable = match pattern {
                TypedPattern::Object { .. } | TypedPattern::Array { .. } | TypedPattern::Literal(_) => false,
                TypedPattern::TypeCheckDeep(t, _, _) => matches!(t, Type::Map { .. }) || super::match_::names_a_list(t),
                _ => true,
            };
            if elidable {
                let (check_ty, _) = pattern_type_check(pattern);
                if is_definitely_subtype(&val_ty, &check_ty) {
                    // Lower expr for side-effects; the owned temp (if any) is registered in the
                    // current scope and released at scope exit — no box allocation to worry about.
                    let _raw = lower_expr(expr, builder, ctx);
                    return builder.const_temp(Const::Bool(true));
                }
            }
            let raw = lower_expr(expr, builder, ctx);
            if let TypedPattern::TypeCheckDeep(target, named_defs, _) = pattern {
                if builder.temp_types.get(&raw) == Some(&val_ty)
                    && super::match_::record_test_is_known(&val_ty, target, named_defs, false)
                {
                    return builder.const_temp(Const::Bool(true));
                }
            }
            // A nullable record or sum is a bare pointer, null for Null: `is Null` and `is` the
            // whole of the rest are pointer tests. Any other target (`(Trip | Null) is Other`) is
            // not decided by the pointer and takes the structural test below.
            if let TypedPattern::TypeCheck(target, _) | TypedPattern::TypeCheckDeep(target, _, _) = pattern {
                if decided_by_null_test(&val_ty, target) {
                    let dst = builder.alloc_temp(Type::Bool);
                    builder.emit(Instruction::IsType { dst, val: raw, ty: (*target).clone() });
                    return dst;
                }
            }
            let sum_raw = crate::repr::sum_type_eligible(&val_ty);
            // `is <Named>` (TypeCheckDeep): the SAME runtime test as a `match ... is R =>` arm, via
            // `lower_match_pattern` (#488). A raw `SumNode` scrutinee (a sum-eligible record union) is
            // not a `TaggedVal*` even though its type is a union: the arm test reads the discriminator
            // off the raw node, and only a schema walk needs a boxed copy, which is materialised here
            // and handed over through `sum_scrut_box` exactly as `lower_match` does for the whole match.
            // Reading the raw node as a box made `x is R` answer false where the arm matched.
            if let TypedPattern::TypeCheckDeep(target, named_defs, _) = pattern {
                let (scrut, sum_box) = if sum_raw {
                    let needs_box = super::match_::sum_deep_test_needs_box(&val_ty, target, named_defs)
                        && !builder.sum_scrut_box.contains_key(&raw);
                    let sum_box = needs_box.then(|| {
                        let json = Type::TypeVar(u32::MAX);
                        let boxed = builder.alloc_temp(json.clone());
                        builder.emit(Instruction::Coerce { dst: boxed, src: raw, from_ty: val_ty.clone(), to_ty: json });
                        builder.sum_scrut_box.insert(raw, boxed);
                        boxed
                    });
                    (raw, sum_box)
                } else if is_nullable_sum(&val_ty)
                    && builder.temp_types.get(&raw).is_some_and(is_nullable_sum)
                    && super::match_::union_discriminator(&val_ty, target, named_defs).is_some()
                {
                    // A variant of a sum that may be null: the tag test on the raw node, as the match arm.
                    (raw, None)
                } else {
                    (box_to_json(raw, &val_ty, builder), None)
                };
                let test = super::match_::lower_match_pattern(
                    &TypedMatchPattern::Is(pattern.clone()),
                    scrut,
                    &val_ty,
                    &TypedExpr::NullLit(lin_common::Span::dummy()),
                    builder,
                    ctx,
                );
                let r = match test {
                    PatternTest::Cond(t) => t,
                    PatternTest::Always => builder.const_temp(Const::Bool(true)),
                };
                if sum_box.is_some() {
                    builder.sum_scrut_box.remove(&raw);
                }
                return r;
            }
            // A raw `SumNode` is always a record, so a test no record can pass is answered statically
            // (no box per test, #491 review): an array pattern, a scalar literal, or a type with no
            // record-shaped member (`is Null`, `is String`, a literal type).
            if sum_raw {
                let never_a_record = match pattern {
                    TypedPattern::Array { .. } => true,
                    TypedPattern::Literal(e) => !super::match_::could_hold_record(&e.ty()),
                    TypedPattern::TypeCheck(ty, _) => !super::match_::could_hold_record(ty),
                    _ => false,
                };
                if never_a_record {
                    return builder.const_temp(Const::Bool(false));
                }
            }
            if builder.temp_types.get(&raw).is_some_and(|held| *held == val_ty) {
                if let Some(record_ty) = super::match_::nr_simple_object_pattern(pattern, &val_ty) {
                    return super::match_::lower_record_pattern_test(pattern, raw, &val_ty, &record_ty, builder, ctx);
                }
            }
            // Every other test needs a boxed TaggedVal*; box a concrete value first. A raw `SumNode`
            // is materialised (as `Has` does): `box_to_json` would forward the raw node unchanged. An
            // object pattern takes the raw node: `lower_object_pattern_test` materialises it itself.
            let val_temp = if sum_raw && !matches!(pattern, TypedPattern::Object { .. }) {
                let json = Type::TypeVar(u32::MAX);
                let boxed = builder.alloc_temp(json.clone());
                builder.emit(Instruction::Coerce { dst: boxed, src: raw, from_ty: val_ty.clone(), to_ty: json });
                boxed
            } else {
                box_to_json(raw, &val_ty, builder)
            };
            // An object pattern (`is { .. }`, and the desugared `is Error`) is a structural
            // shape + value-constraint check, NOT a bare tag check. `pattern_type_check` maps
            // an object pattern to `Type::Never` (tag 0xFF) which would never match — route it
            // through the shared object-pattern test (field presence + discriminant equality),
            // the same path match-arm `is { .. }` uses.
            if let TypedPattern::Array { elements, rest, .. } = pattern {
                // `x is [1, y]`: shape + element sub-tests, as the match-arm path does.
                let r = match lower_array_pattern_test(elements, rest.is_some(), val_temp, builder, ctx) {
                    PatternTest::Cond(t) => t,
                    PatternTest::Always => builder.const_temp(Const::Bool(true)),
                };
                return r;
            }
            if matches!(pattern, TypedPattern::Object { .. }) {
                let r = match lower_object_pattern_test(pattern, val_temp, &val_ty, false, builder, ctx) {
                    PatternTest::Cond(t) => t,
                    PatternTest::Always => builder.const_temp(Const::Bool(true)),
                };
                return r;
            }
            // A literal pattern or a literal type (`x is "r"`, `x is StopId` with
            // `StopId = "r" | "o"`) compares by VALUE (ADR-010) — see `lower_literal_type_test`.
            let literal_test = match pattern {
                TypedPattern::Literal(_) => Some(super::match_::lower_match_pattern(
                    &TypedMatchPattern::Is(pattern.clone()),
                    val_temp,
                    &Type::TypeVar(u32::MAX),
                    &TypedExpr::NullLit(lin_common::Span::dummy()),
                    builder,
                    ctx,
                )),
                TypedPattern::TypeCheck(ty, _) => super::match_::lower_literal_type_test(
                    ty, val_temp, &Type::TypeVar(u32::MAX), builder, ctx,
                ),
                _ => None,
            };
            if let Some(test) = literal_test {
                let r = match test {
                    PatternTest::Cond(t) => t,
                    PatternTest::Always => builder.const_temp(Const::Bool(true)),
                };
                return r;
            }
            let dst = builder.alloc_temp(Type::Bool);
            let (check_ty, _span) = pattern_type_check(pattern);
            if super::match_::names_a_checked_map(&check_ty)
                || (super::match_::names_a_list(&check_ty) && !super::match_::list_test_decided_by_tag(&val_ty, &check_ty))
            {
                builder.emit(Instruction::MatchesSchema { dst, val: val_temp, target: check_ty, named_defs: vec![], deferred: false });
                return dst;
            }
            builder.emit(Instruction::IsType {
                dst,
                val: val_temp,
                ty: check_ty,
            });
            dst
        }

        TypedExpr::IndexSet { object, key, value, obj_ty, span } => {
            // A write into a nested record the body reads at its declared type, while the caller stores it at a
            // wider layout, goes to the stored record itself: reading it at the declared type would write a copy.
            if let (TypedExpr::Coerce { expr: place, from, to, .. }, TypedExpr::StringLit(name, _, _)) = (object.as_ref(), key.as_ref()) {
                let reads_a_place = matches!(place.as_ref(), TypedExpr::Index { .. } | TypedExpr::FieldGet { .. });
                let same_slot = Type::sealed_fields(from).zip(Type::sealed_fields(to)).is_some_and(|(sf, df)| sf.get(name.as_str()).is_some() && sf.get(name.as_str()) == df.get(name.as_str()));
                if reads_a_place && same_slot {
                    let rewritten = TypedExpr::IndexSet { object: place.clone(), key: key.clone(), value: value.clone(), obj_ty: from.clone(), span: *span };
                    return lower_expr(&rewritten, builder, ctx);
                }
            }
            // The rewrites below fit the value to the slot. The assignment still evaluates to the value as
            // written, at its own type, so `lower_stored` is told how many conversions they wrapped it in.
            let source: &TypedExpr = value;
            let mut wraps = 0;
            // #154: storing a fresh scalar array literal into an `AnyVal[]` / `{ String: AnyVal }`
            // slot builds it tagged.
            let slot_is_anyval = match obj_ty {
                Type::Array(i) => i.is_any_val(),
                Type::Map { value: v, .. } => v.is_any_val(),
                _ => false,
            };
            let retagged_value = if slot_is_anyval { super::coerce::retag_fresh_literal_for_anyval(value) } else { None };
            let retagged_box;
            let value: &Box<TypedExpr> = match retagged_value {
                Some(re) => {
                    retagged_box = Box::new(re);
                    &retagged_box
                }
                None => value,
            };
            let copied_box;
            let value: &Box<TypedExpr> = match tuple_entering_list(value, obj_ty, key) {
                Some(c) => {
                    copied_box = Box::new(c);
                    wraps += 1;
                    &copied_box
                }
                None => value,
            };
            let entering_box;
            let record_field = match key.as_ref() {
                TypedExpr::StringLit(name, _, _) => {
                    Type::sealed_fields(obj_ty).and_then(|fields| fields.get(name))
                }
                _ => None,
            };
            let entered = slot_type(obj_ty, key)
                .and_then(|slot| entering_slot(value, slot))
                .or_else(|| record_field.and_then(|slot| literal_entering_slot(value, slot)))
                .or_else(|| match obj_ty.without_null().unwrap_or_else(|| obj_ty.clone()) {
                    Type::Map { value: slot, .. } => record_entering_map_slot(value, &slot),
                    _ => None,
                });
            let value: &Box<TypedExpr> = match entered {
                Some(e) => {
                    entering_box = Box::new(e);
                    wraps += 1;
                    &entering_box
                }
                None => value,
            };
            let key_ty = key.ty();
            // A value that the slot holds only as a copy of its own.
            let copied_box;
            let copy_to = slot_type(obj_ty, key)
                .or(record_field)
                .filter(|slot| super::coerce::needs_own_copy(&value.ty(), slot));
            let value: &Box<TypedExpr> = match copy_to {
                Some(slot) => {
                    copied_box = Box::new(TypedExpr::Coerce { expr: value.clone(), from: value.ty(), to: slot.clone(), span: value.span() });
                    wraps += 1;
                    &copied_box
                }
                None => value,
            };
            let val_ty = value.ty();
            // SUM-NODE FIELD WRITE: `a["f"] = v` with `a` a sum-typed place the checker narrowed to one
            // variant. The write goes into the node's own payload slot (the setter retains the new value
            // and releases the old), so the source stays owned like a packed-record field write.
            if crate::repr::sum_type_eligible(obj_ty) {
                if let TypedExpr::StringLit(name, _, _) = key.as_ref() {
                    let obj_temp = lower_expr(object, builder, ctx);
                    let val_ty = value.ty();
                    let (val_temp, result) = lower_stored(source, value, wraps, true, builder, ctx);
                    builder.emit(Instruction::FieldSet {
                        object: obj_temp,
                        field: name.clone(),
                        value: val_temp,
                        obj_ty: obj_ty.clone(),
                        val_ty,
                    });
                    return result;
                }
            }
            // SEALED-RECORD FIELD WRITE (the write counterpart of the FieldGet fast path above):
            // `rec["field"] = value` over a sealed-scalar record with a compile-time string key that
            // names a STATICALLY PRESENT field → a constant-offset packed-struct store (codegen
            // `FieldSet`), NOT the dynamic `lin_object_set` path. A sealed record is a packed heap
            // struct with no runtime key table, so `lin_object_set` reads its packed bytes as a
            // LinObject header and crashes (the index-cap underflow). For a SCALAR field this is a
            // direct store; for a HEAP field codegen releases the old pointer and retains the new, so
            // the source value stays owned (released at scope exit) — exactly the object-set retain
            // semantics, so we do NOT transfer/consume the value. An absent field is statically Null
            // (§6.1); we fall through to the generic path which the codegen handles (object branch),
            // but a sealed record can never carry an extra field, so this is effectively a no-op
            // write — still safer to route present fields here and leave the rest to the fallback.
            let boxed_elem_write = is_boxed_elem_write(object, key, obj_ty);
            if !boxed_elem_write && is_sealed_scalar_repr(obj_ty) {
                if let TypedExpr::StringLit(name, _, _) = key.as_ref() {
                    let present = matches!(obj_ty,
                        Type::Object { fields, .. } if fields.contains_key(name));
                    if present {
                        // Lower object then value (the value may reference the object's fields, e.g.
                        // `rng["state"] = rng["state"] + rng["inc"]`; reading first is correct).
                        let obj_temp = lower_expr(object, builder, ctx);
                        let (val_temp, result) = lower_stored(source, value, wraps, false, builder, ctx);
                        let object_full_ty = object.ty();
                        if is_nullable_sealed_record(&object_full_ty) {
                            // The container is a raw NULLABLE record pointer (`m["k"]` over a record
                            // map, or a nullable record field) whose static type was stripped to the
                            // inner record for this write (#141). Guard on null (a write through an
                            // absent record is a no-op), then pun the pointer to the packed record
                            // (identity cast) so the FieldSet's operand repr matches its `obj_ty`.
                            let null_c = builder.const_temp(Const::Null);
                            let is_null_t = builder.alloc_temp(Type::Bool);
                            builder.emit(Instruction::Binary {
                                dst: is_null_t,
                                op: BinOp::Eq,
                                lhs: obj_temp,
                                rhs: null_c,
                                operand_ty: object_full_ty.clone(),
                                ty: Type::Bool,
                            });
                            let skip_bb = builder.alloc_block("nr_set_null");
                            let set_bb = builder.alloc_block("nr_set_hit");
                            let merge_bb = builder.alloc_block("nr_set_mrg");
                            builder.terminate(Terminator::CondJump {
                                cond: is_null_t,
                                then_block: skip_bb,
                                else_block: set_bb,
                            });
                            builder.switch_to(skip_bb);
                            builder.terminate(Terminator::Jump(merge_bb));
                            builder.switch_to(set_bb);
                            let inner = builder.alloc_temp(obj_ty.clone());
                            builder.emit(Instruction::Coerce {
                                dst: inner,
                                src: obj_temp,
                                from_ty: object_full_ty,
                                to_ty: obj_ty.clone(),
                            });
                            builder.emit(Instruction::FieldSet {
                                object: inner,
                                field: name.clone(),
                                value: val_temp,
                                obj_ty: obj_ty.clone(),
                                val_ty,
                            });
                            builder.terminate(Terminator::Jump(merge_bb));
                            builder.switch_to(merge_bb);
                            return result;
                        }
                        builder.emit(Instruction::FieldSet {
                            object: obj_temp,
                            field: name.clone(),
                            value: val_temp,
                            obj_ty: obj_ty.clone(),
                            val_ty,
                        });
                        // `FieldSet` does not consume `val_temp`: codegen retains the field's own
                        // reference, and `rc_insert` borrows the value for the store.
                        return result;
                    }
                }
            }
            let record_by_pointer = map_held_field_takes_record(obj_ty, key, &val_ty);
            // Borrow the container (a bare `LocalGet` of a concrete-RC array/object): a store
            // writes THROUGH the container without needing to own it, so skip the retain/release
            // the owning load would emit. The KEY and VALUE are lowered FIRST so the borrowed base
            // load is the last thing before the `IndexSet` — neither sub-expression can then leave
            // a dangling borrow by reassigning the container global. The owning fallback keeps the
            // original base→key→value order (its retain makes ordering immaterial).
            // `obj_ty` defaults to the typed-AST container type, but auto-vivification can replace an
            // erased intermediate type (`TypeVar | Null`) with the real `Map | Null` it reconstructs;
            // codegen routes the leaf set off this type, so adopt the vivify-returned one when it fires.
            let mut obj_ty = obj_ty.clone();
            let mut absent_container: Option<Temp> = None;
            // `m[k] = v` through a variable holding `{ K: V } | Null`: the box it holds, borrowed, and
            // the map taken from it only where the store runs.
            let borrows_nullable_map = !boxed_elem_write && is_nullable_map_var(object, &obj_ty);
            let (obj_temp, key_temp, val_temp, result) =
                if borrows_nullable_map {
                    let key_temp = lower_expr(key, builder, ctx);
                    let (val_temp, result) = lower_stored(source, value, wraps, false, builder, ctx);
                    let (held, held_ty) = lower_var_box_borrowed(object, builder, ctx);
                    let null = builder.const_temp(Const::Null);
                    let is_null = builder.alloc_temp(Type::Bool);
                    builder.emit(Instruction::Binary {
                        dst: is_null,
                        op: BinOp::Eq,
                        lhs: held,
                        rhs: null,
                        operand_ty: held_ty.clone(),
                        ty: Type::Bool,
                    });
                    absent_container = Some(is_null);
                    (held, key_temp, val_temp, result)
                } else if boxed_elem_write {
                    // `rows[i]["f"] = v` (or a nested `rows[i]["pt"]["x"] = v`) over a BOXED `Object[]` of
                    // records (one that is not array-packable): the element is a shared dynamic record, so
                    // the write goes to THAT element (reference semantics, like a packed array's aliased
                    // element) instead of to a projected copy that is then dropped. The key and the value
                    // are lowered first; the element chain is read last as an owned `AnyVal` box and set
                    // through the dynamic path, which dispatches on the element's tag (`TAG_MAP` and
                    // `TAG_RECORD` both write in place).
                    let key_temp = lower_expr(key, builder, ctx);
                    let (val_temp, result) = lower_stored(source, value, wraps, false, builder, ctx);
                    let elem = lower_boxed_elem_chain(object, builder, ctx)
                        .expect("is_boxed_elem_write guarantees a lowerable chain");
                    obj_ty = Type::TypeVar(u32::MAX);
                    (elem, key_temp, val_temp, result)
                } else if lower_container_base_borrowed_check(object, ctx) {
                    let key_temp = lower_expr(key, builder, ctx);
                    let (val_temp, result) = lower_stored(source, value, wraps, false, builder, ctx);
                    let obj_temp = lower_container_base_borrowed(object, builder, ctx)
                        .unwrap_or_else(|| lower_expr(object, builder, ctx));
                    (obj_temp, key_temp, val_temp, result)
                } else {
                    // AUTO-VIVIFY intermediate map levels (the WRITE counterpart of the read
                    // null-propagation, spec §6.1). For `m[k1][k2] = v` the `object` here is the
                    // intermediate `Index(m, k1)`; if that intermediate is a MAP that is absent,
                    // `lower_index_get_or_create` creates and stores an empty map of its value type
                    // first, so the leaf set below targets a real container instead of silently
                    // no-opping. Records/arrays/scalars return `None` and fall back to the plain read.
                    let obj_temp = match lower_index_get_or_create(object, builder, ctx) {
                        Some((t, real_ty)) => {
                            // Adopt the reconstructed real `Map | Null` container type so codegen's
                            // leaf-set routing sees a concrete map shape, not the erased typed-AST one.
                            obj_ty = real_ty;
                            t
                        }
                        None => match lower_nullable_array_container(object, &obj_ty, builder, ctx) {
                            Some((t, is_null)) => {
                                if matches!(obj_ty, Type::Array(_)) {
                                    absent_container = Some(is_null);
                                }
                                t
                            }
                            None => lower_expr(object, builder, ctx),
                        },
                    };
                    let key_temp = lower_expr(key, builder, ctx);
                    let (val_temp, result) = lower_stored(source, value, wraps, false, builder, ctx);
                    (obj_temp, key_temp, val_temp, result)
                };
            // D3b: unsealed boxed Object value stored into a narrower unsealed Object Map slot —
            // project into a fresh narrower copy so extra fields are severed before insertion.
            // The projected temp is fresh (RC=1 from codegen projection); the container's
            // `lin_object_set` will retain it, so we use Transfer semantics (unregister) rather
            // than Retain to avoid RC inflation.  The original val_temp stays owned and is
            // released at scope exit (via its existing entry in the owned-temps table).
            let (val_temp, val_ty) = if let Type::Map { value: map_val_ty, .. } = &obj_ty {
                if anon_object_slot_repr_differs(&val_ty, map_val_ty) {
                    let narrow_ty = *map_val_ty.clone();
                    let proj = builder.alloc_temp(narrow_ty.clone());
                    builder.emit(Instruction::Coerce {
                        dst: proj,
                        src: val_temp,
                        from_ty: val_ty.clone(),
                        to_ty: narrow_ty.clone(),
                    });
                    // Fresh — transfer (not retain): unregister so the map's retain is the sole ref.
                    (proj, narrow_ty)
                } else {
                    (val_temp, val_ty)
                }
            } else {
                (val_temp, val_ty)
            };
            // `arr[i] = v` transfers a reference into the container exactly like the
            // `lin_array_set`/`lin_object_set` intrinsics (codegen routes both through the
            // same `emit_array_set`/`emit_object_set` helpers). Balance ownership of the
            // stored value with the matching rule:
            //   - Array/FixedArray store via `lin_array_set` MOVES a union box (raw struct
            //     copy, no inner retain) ⇒ consume: a fresh union source is unregistered (and
            //     its orphaned box shell freed below), a borrowed one is retained.
            //   - Object/Named (and the runtime-dispatched TypeVar/Union case, where codegen
            //     adds a `lin_tagged_retain` on the array branch so both branches are retain-
            //     style) store via `lin_object_set`, which RETAINS the inner ⇒ no consume.
            // A concrete heap value is consumed by every store regardless of this flag.
            // UNBOXED SUM TYPE (#194): a `Shape[]` / `(Shape | Null)[]` is a BOXED array (the element
            // slot is the dynamic AnyVal wildcard, see the MakeArray lowering), but a sum-typed VALUE is
            // a raw `*SumNode` (or nullable one) — not a `TaggedVal*`. Storing it raw made the array
            // read the node pointer as a box (`true` / pointer-as-integer). Materialize it into a
            // fresh independent box first (as `MakeArray`/`push` do); the source keeps its own +1
            // (released by its scope), the array MOVES the box, and only the orphaned box shell is
            // freed after the store.
            let sum_slot_store = match &obj_ty {
                // A dynamic element (`AnyVal[]`, a union array) holds boxes too, so a sum value stored
                // into it is boxed the same way.
                Type::Array(inner) => {
                    (crate::repr::sum_type_eligible(inner)
                        || is_nullable_sum(inner)
                        || matches!(**inner, Type::TypeVar(_) | Type::Union(_)))
                        && (crate::repr::sum_type_eligible(&val_ty) || is_nullable_sum(&val_ty))
                }
                // A tuple holding a sum is tagged, so any sum-typed value needs the same box.
                Type::FixedArray(_) => crate::repr::sum_type_eligible(&val_ty) || is_nullable_sum(&val_ty),
                // A record with no packed layout is a map, whose field slot holds a box.
                Type::Object { .. } if Type::sealed_fields(&obj_ty).is_none() => {
                    crate::repr::sum_type_eligible(&val_ty) || is_nullable_sum(&val_ty)
                }
                // A container known only at run time holds boxes, whatever it turns out to be.
                Type::TypeVar(_) | Type::Union(_) if !crate::repr::sum_type_eligible(&obj_ty) && !is_nullable_sum(&obj_ty) => {
                    crate::repr::sum_type_eligible(&val_ty) || is_nullable_sum(&val_ty)
                }
                _ => false,
            };
            // A sum value stored into an array of the same sum goes in as the node itself: codegen
            // wraps it in a keep-packed `TAG_SUMNODE` box that takes over the consumed reference.
            let keep_packed_sum_store = sum_slot_store
                && matches!(&obj_ty, Type::Array(inner)
                    if crate::repr::sum_type_eligible(inner)
                        && crate::repr::sum_type_eligible(&val_ty)
                        && Type::same_sum_tags(inner, &val_ty));
            let (val_temp, val_ty) = if sum_slot_store && !keep_packed_sum_store {
                let dyn_ty = Type::TypeVar(u32::MAX);
                let boxed = if matches!(obj_ty, Type::FixedArray(_)) && Type::sum_type_or_null(&val_ty) {
                    super::coerce::box_sum_for_slot(val_temp, builder)
                } else {
                    coerce_to_slot_type(val_temp, &val_ty, &dyn_ty, builder)
                };
                (boxed, dyn_ty)
            } else {
                (val_temp, val_ty)
            };
            // A record stored into a field of a map goes in as the record itself; a raw store would materialise a copy.
            let (val_temp, val_ty) = if record_by_pointer {
                let dyn_ty = Type::TypeVar(u32::MAX);
                (coerce_to_slot_type(val_temp, &val_ty, &dyn_ty, builder), dyn_ty)
            } else {
                (val_temp, val_ty)
            };
            // A sealed-record array store COPIES the element struct's payload (`lin_sealed_array_set`
            // retains heap fields per descriptor); the source struct stays OWNED and is released at
            // scope exit (dropping its heap fields, balancing the retains). Skip the transfer.
            //
            // A SEALED-repr element set into a BOXED (tagged `Object[]`) array is the index-set
            // analogue of `push_sealed_elem_into_tagged`: codegen MATERIALIZES a fresh boxed
            // LinObject from the sealed struct (retaining its heap fields into the new object) and
            // stores THAT — it does NOT store the source struct pointer. So the source must STAY
            // OWNED (released at scope exit, dropping its heap fields, balancing the materialization's
            // per-field retains). A container-insert Retain here would add a reference the
            // array never holds → a per-set leak of the source struct (ASan-confirmed once the
            // materialization crash was fixed); `rc_insert` borrows the source for this store.
            // Array writes are positive-only, like reads: codegen faults on a negative index. A key
            // that is a provably non-negative range IV needs no such test.
            let set_nonneg = builder.nonneg_range_ivs.contains(&key_temp);
            // A nested write through an absent map key is a no-op (spec §7.1): the leaf write runs
            // only when the key was present, so its bounds check applies to the stored array alone.
            let skip_merge = absent_container.map(|is_null| {
                let skip_bb = builder.alloc_block("aset_absent");
                let set_bb = builder.alloc_block("aset_present");
                let merge_bb = builder.alloc_block("aset_mrg");
                builder.terminate(Terminator::CondJump { cond: is_null, then_block: skip_bb, else_block: set_bb });
                builder.switch_to(skip_bb);
                builder.terminate(Terminator::Jump(merge_bb));
                builder.switch_to(set_bb);
                merge_bb
            });
            // Read again here: a box used in the block that read it needs no reference of its own.
            let obj_temp = if borrows_nullable_map {
                let (held, held_ty) = lower_var_box_borrowed(object, builder, ctx);
                let map = builder.alloc_temp(obj_ty.clone());
                builder.emit(Instruction::Coerce { dst: map, src: held, from_ty: held_ty, to_ty: obj_ty.clone() });
                map
            } else {
                obj_temp
            };
            // A write made as to an `AnyVal` needs the object boxed, and a value typed by its alias
            // may be held as the record itself.
            let obj_temp = match builder.temp_types.get(&obj_temp) {
                Some(held) if obj_ty.is_any_val() && (is_sealed_scalar_repr(held) || is_nullable_sealed_record(held)) => {
                    let held = held.clone();
                    coerce_to_slot_type(obj_temp, &held, &obj_ty, builder)
                }
                _ => obj_temp,
            };
            builder.emit(Instruction::IndexSet {
                object: obj_temp,
                key: key_temp,
                value: val_temp,
                obj_ty: obj_ty.clone(),
                key_ty,
                val_ty: val_ty.clone(),
                nonneg: set_nonneg,
                proven_inbounds: false,
            });
            if let Some(merge_bb) = skip_merge {
                builder.terminate(Terminator::Jump(merge_bb));
                builder.switch_to(merge_bb);
            }
            // The assignment EXPRESSION evaluates to the assigned value (spec §8 / §27 rule 8).
            // The container now owns ONE reference to what was stored (handed over by `rc_insert` at
            // the store, or taken by the runtime store). Where the result is that same temp,
            // `rc_insert` keeps it live past the store and gives a consuming caller (block tail, `if`
            // merge, `return`) its own reference — exactly the `LocalSet` model.
            result
        }
    }
}

/// Lower the value of a store. `stored` is `source` as the slot takes it, `wraps` conversions around
/// it. Returns what the store takes and what the assignment evaluates to, which every consumer reads
/// as `source`'s type. `into_node` builds the value straight into a sum type's node.
///
/// A value that is read from somewhere is lowered once and converted for the slot, and is itself the
/// result, so a write through the result is a write to it. A literal is built as the slot takes it,
/// and converted back for the result; nothing reads the result of most stores, and
/// `FuncBuilder::finish` drops the conversion then.
fn lower_stored(
    source: &TypedExpr,
    stored: &TypedExpr,
    wraps: u32,
    into_node: bool,
    builder: &mut FuncBuilder,
    ctx: &mut LowerCtx,
) -> (Temp, Temp) {
    let lower = |e: &TypedExpr, builder: &mut FuncBuilder, ctx: &mut LowerCtx| match e {
        TypedExpr::Coerce { expr, to, .. } if into_node => lower_value_into_slot(expr, to, builder, ctx),
        _ => lower_expr(e, builder, ctx),
    };
    if std::ptr::eq(source, stored) {
        let value = lower(source, builder, ctx);
        return (value, value);
    }
    let literal = matches!(source, TypedExpr::MakeObject { .. } | TypedExpr::MakeArray { .. });
    if !literal && wraps > 0 {
        let held = lower_expr(source, builder, ctx);
        let slot = ctx.fresh_slot();
        builder.slots.insert(slot, held);
        let mut converted = stored.clone();
        let mut inner = &mut converted;
        for _ in 0..wraps {
            let TypedExpr::Coerce { expr, .. } = inner else { unreachable!("each rewrite of a stored value wraps it") };
            inner = expr;
        }
        *inner = TypedExpr::LocalGet { slot, ty: source.ty(), span: source.span() };
        let value = lower(&converted, builder, ctx);
        builder.slots.remove(&slot);
        return (value, held);
    }
    let value = lower(stored, builder, ctx);
    let first = builder.temp_count;
    let result = coerce_to_slot_type(value, &stored.ty(), &source.ty(), builder);
    builder.store_results.extend((first..builder.temp_count).map(Temp));
    (value, result)
}

use crate::repr::index_receiver_is_map;

/// True for the element chain `rows[i]` / `rows[i]["pt"]` / ... over a BOXED `Object[]` of a sealed record
/// (an array that is not array-packable): every step is an `Index` whose base is either that array or
/// a sealed record read by a literal field name that is itself such a chain.
fn is_boxed_elem_chain(e: &TypedExpr) -> bool {
    let TypedExpr::Index { object: base, key, .. } = e else { return false };
    let bt = base.ty();
    if let Type::Array(el) = &bt {
        return is_sealed_scalar_repr(el) && !is_sealed_scalar_array(&bt);
    }
    if is_sealed_scalar_repr(&bt) {
        if let (TypedExpr::StringLit(n, _, _), Type::Object { fields, .. }) = (key.as_ref(), &bt) {
            return fields.contains_key(n.as_str()) && is_boxed_elem_chain(base);
        }
    }
    false
}

/// `chain["f"] = v` where `chain` is a boxed-array element chain (`is_boxed_elem_chain`) and `"f"` is a
/// declared field of the record it yields.
fn is_boxed_elem_write(object: &TypedExpr, key: &TypedExpr, obj_ty: &Type) -> bool {
    let TypedExpr::StringLit(name, _, _) = key else { return false };
    let Type::Object { fields, .. } = obj_ty else { return false };
    is_sealed_scalar_repr(obj_ty) && fields.contains_key(name.as_str()) && is_boxed_elem_chain(object)
}

/// Lower a boxed-array element chain to an OWNED `AnyVal` box that SHARES the element's record:
/// the element read is a tagged-array get (a retained box over the same map / record), a field step is a
/// dynamic string-key get on that box. Writing through the box therefore writes the array's element.
fn lower_boxed_elem_chain(e: &TypedExpr, builder: &mut FuncBuilder, ctx: &mut LowerCtx) -> Option<Temp> {
    let TypedExpr::Index { object: base, key, .. } = e else { return None };
    let any = Type::TypeVar(u32::MAX);
    let bt = base.ty();
    if let Type::Array(_) = &bt {
        let (array_temp, idx_temp) = if lower_container_base_borrowed_check(base, ctx) {
            let i = lower_expr(key, builder, ctx);
            let a = lower_container_base_borrowed(base, builder, ctx).unwrap_or_else(|| lower_expr(base, builder, ctx));
            (a, i)
        } else {
            let a = lower_expr(base, builder, ctx);
            let i = lower_expr(key, builder, ctx);
            (a, i)
        };
        let elem = builder.alloc_temp(any.clone());
        builder.emit(Instruction::Index {
            dst: elem,
            object: array_temp,
            key: idx_temp,
            obj_ty: Type::Array(Box::new(any.clone())),
            key_ty: key.ty(),
            result_ty: any.clone(),
            nonneg: false,
            proven_inbounds: false,
        });
        return Some(elem);
    }
    let parent = lower_boxed_elem_chain(base, builder, ctx)?;
    let key_temp = lower_expr(key, builder, ctx);
    let child = builder.alloc_temp(any.clone());
    builder.emit(Instruction::Index {
        dst: child,
        object: parent,
        key: key_temp,
        obj_ty: any.clone(),
        key_ty: key.ty(),
        result_ty: any.clone(),
        nonneg: false,
        proven_inbounds: false,
    });
    Some(child)
}

/// Whether an `IndexSet` of `val_ty` into `obj_ty` leaves the SOURCE value owned by its scope: codegen copies or
/// materialises the value into a box that carries the slot's own reference, so no container-insert reference is
/// taken and the instruction does not consume the value. The ONE predicate behind the lowering's carve-outs, the
/// exact verifier and the insertion pass (#338).
///  - `set_sealed_elem_into_tagged`: a packed record into a boxed (map / object / tagged-array) slot is
///    materialised into a fresh box;
///  - `nr_into_dynamic_slot`: a raw nullable sealed record into a dynamic slot is boxed by codegen.
///  - a sum node into a map is materialised and boxed (`emit_map_set`, sum arm).
/// (The third carve-out, `sum_slot_store`, rewrites the stored value into a fresh box that the array MOVES in, so
/// the IR's `IndexSet` already consumes its own temp: nothing to share there.)
pub fn index_set_source_stays_owned(obj_ty: &Type, val_ty: &Type) -> bool {
    (is_sealed_scalar_repr(val_ty) && !is_sealed_scalar_array(obj_ty))
        // a sum node stored into a map is materialised into a map and boxed (`emit_map_set`'s sum arm); the node stays owned
        || (matches!(obj_ty, Type::Map { .. }) && crate::repr::sum_type_eligible(val_ty))
        || ((is_nullable_sealed_record(val_ty) || crate::repr::is_named_nullable_union(val_ty))
            && index_set_dynamic_container(obj_ty))
}

/// True when an index-set destination container stores BOXED (`TaggedVal`) slots, so a raw nullable
/// sealed record stored into it is boxed by codegen (mirrors `dyn_container` in codegen's
/// `compile_ir_index_set`). A typed `(T | Null)[]` / `{ K: T | Null }` slot holds the raw pointer.
pub(crate) fn index_set_dynamic_container(t: &Type) -> bool {
    fn dyn_slot(t: &Type) -> bool {
        matches!(t, Type::TypeVar(_))
            || matches!(t, Type::Union(_))
    }
    match t {
        Type::Array(e) => dyn_slot(e),
        Type::FixedArray(_) => true,
        // A map slot is ALWAYS a boxed `TaggedVal`, so a raw nullable record stored into a `{ K: Row }`
        // map (`result[k] = a[k]`, `a[k]: Row | Null`) is boxed too (#273: `merge` stored the raw struct
        // pointer as a box -> garbage values + a leaked struct per entry).
        Type::Map { value: e, .. } => dyn_slot(e) || is_sealed_scalar_repr(e),
        // A record with no packed layout is a map.
        Type::Object { .. } if Type::sealed_fields(t).is_none() => true,
        Type::TypeVar(_) => true,
        Type::Union(vs) => vs.iter().filter(|v| !matches!(v, Type::Null)).any(index_set_dynamic_container),
        _ => false,
    }
}

/// A type whose value really is a heap `TaggedVal*` box: a `Union` or a `TypeVar` that is not a
/// `*SumNode` (sum), a raw nullable record/sum or a named-nullable. A `Named` alias is NOT one: it
/// is a raw pointer (a sealed record or a sum node) and freeing it as a box frees the live value.
fn is_tagged_box_ty(ty: &Type) -> bool {
    matches!(ty, Type::Union(_) | Type::TypeVar(_))
        && !crate::repr::sum_type_eligible(ty)
        && !is_nullable_sum(ty)
        && !is_nullable_sealed_record(ty)
        && !crate::repr::is_named_nullable_union(ty)
}

struct FnUnit {
    slots: Vec<usize>,
    name: String,
    min_pos: usize,
    fn_deps: Vec<usize>,
    bind_deps: Vec<(usize, String)>,
    span: lin_common::Span,
}

fn stmt_binders(stmt: &TypedStmt) -> Vec<usize> {
    match stmt {
        TypedStmt::Val { slot, .. } | TypedStmt::Var { slot, .. } => vec![*slot],
        TypedStmt::Destructure { obj_slot, fields, rest, .. } => {
            let mut v = vec![*obj_slot];
            v.extend(fields.iter().map(|f| f.1));
            v.extend(*rest);
            v
        }
        TypedStmt::ArrayDestructure { arr_slot, elements, rest, .. } => {
            let mut v = vec![*arr_slot];
            v.extend(elements.iter().map(|e| e.1));
            v.extend(rest.as_ref().map(|r| r.0));
            v
        }
        _ => Vec::new(),
    }
}

/// `{ val t = r["f"]; if t != null then t else d }` (which `??` desugars to), where `r` is a record
/// that may be absent and `f` is never Null, asks only whether `r` is there. Rewritten to
/// `{ val t = r; if t != null then t["f"] else d }`, it reads the field at its own type instead of
/// joining it with `Null` in a box first.
fn branch_before_field_read(stmts: &[TypedStmt], expr: &TypedExpr, ty: &Type, span: lin_common::Span) -> Option<TypedExpr> {
    let [TypedStmt::Val { slot, value: TypedExpr::Index { object, key, .. }, .. }] = stmts else { return None };
    let TypedExpr::If { cond, then_br, else_br, result_type, .. } = expr else { return None };
    let TypedExpr::BinaryOp { left, op: BinOp::NotEq, right, .. } = cond.as_ref() else { return None };
    let tests_slot = matches!(left.as_ref(), TypedExpr::LocalGet { slot: s, .. } if s == slot)
        && matches!(right.as_ref(), TypedExpr::NullLit(_));
    let yields_slot = matches!(then_br.as_ref(), TypedExpr::LocalGet { slot: s, .. } if s == slot);
    if !tests_slot || !yields_slot || !is_raw_nullable_ptr_expr(object) {
        return None;
    }
    let TypedExpr::StringLit(name, _, _) = key.as_ref() else { return None };
    let object_ty = object.ty();
    let fields = crate::repr::nullable_sealed_record(&object_ty)?;
    let field_ty = fields.get(name.as_str())?.clone();
    // Only a type that says outright it has no Null: a union, an alias or a type variable might.
    let never_null = field_ty.is_numeric()
        || matches!(
            field_ty,
            Type::Bool | Type::Str | Type::StrLit(_) | Type::Array(_) | Type::FixedArray(_) | Type::Map { .. } | Type::Object { .. }
        );
    if !never_null {
        return None;
    }
    let mut mentioned = std::collections::HashSet::new();
    expr_mentions(else_br, &mut mentioned);
    if mentioned.contains(slot) {
        return None;
    }
    let Type::Union(members) = &object_ty else { return None };
    let record_ty = members.iter().find(|m| !matches!(m, Type::Null))?.clone();
    let get = |ty: Type| Box::new(TypedExpr::LocalGet { slot: *slot, ty, span });
    Some(TypedExpr::Block {
        stmts: vec![TypedStmt::Val { slot: *slot, value: (**object).clone(), ty: object_ty.clone(), name: None, annotated: false, span }],
        expr: Box::new(TypedExpr::If {
            cond: Box::new(TypedExpr::BinaryOp {
                left: get(object_ty.clone()),
                op: BinOp::NotEq,
                right: Box::new(TypedExpr::NullLit(span)),
                result_type: Type::Bool,
                span,
            }),
            then_br: Box::new(TypedExpr::Index {
                object: get(record_ty),
                key: key.clone(),
                result_type: field_ty,
                span,
            }),
            else_br: else_br.clone(),
            result_type: result_type.clone(),
            span,
        }),
        ty: ty.clone(),
        span,
    })
}

/// Every slot of the enclosing block that `expr` reads, assigns or captures.
pub(super) fn expr_mentions(expr: &TypedExpr, out: &mut std::collections::HashSet<usize>) {
    match expr {
        TypedExpr::LocalGet { slot, .. } => {
            out.insert(*slot);
        }
        TypedExpr::LocalSet { slot, value, .. } => {
            out.insert(*slot);
            expr_mentions(value, out);
        }
        TypedExpr::Function { captures, .. } => out.extend(captures.iter().map(|c| c.outer_slot)),
        _ => crate::monomorphize::for_each_child(expr, &mut |c| expr_mentions(c, out)),
    }
}

/// Lower a block that declares local functions. The checker declares them all up front, so a
/// function may capture one written after it, and every captured value must exist when its closure
/// is built. A function, or a group of mutually recursive ones, is lowered at its own position, or
/// as soon after it as everything it captures exists (the functions it captures and the
/// `val`/`var`/destructured bindings of this block). A statement that uses one earlier forces it,
/// lowering the functions it needs first; if a binding it captures is not initialised by then, that
/// is a use before initialisation.
fn lower_block_with_local_fns(
    stmts: &[TypedStmt],
    inner: &std::collections::HashMap<usize, usize>,
    order: &[Vec<usize>],
    builder: &mut FuncBuilder,
    ctx: &mut LowerCtx,
) {
    use std::collections::{HashMap, HashSet};
    let unit_of_slot: HashMap<usize, usize> =
        order.iter().enumerate().flat_map(|(u, c)| c.iter().map(move |s| (*s, u))).collect();
    let mut binder_pos: HashMap<usize, usize> = HashMap::new();
    for (i, s) in stmts.iter().enumerate() {
        if !matches!(s, TypedStmt::Val { slot, value: TypedExpr::Function { .. }, .. } if inner.contains_key(slot)) {
            for b in stmt_binders(s) {
                binder_pos.insert(b, i);
            }
        }
    }
    let units: Vec<FnUnit> = order
        .iter()
        .enumerate()
        .map(|(u, slots)| {
            let mut fn_deps = Vec::new();
            let mut bind_deps = Vec::new();
            let mut span = lin_common::Span::dummy();
            for slot in slots {
                if let TypedStmt::Val { value: TypedExpr::Function { captures, .. }, span: sp, .. } = &stmts[inner[slot]] {
                    span = *sp;
                    for c in captures {
                        if let Some(&d) = unit_of_slot.get(&c.outer_slot) {
                            if d != u && !fn_deps.contains(&d) {
                                fn_deps.push(d);
                            }
                        } else if let Some(&pos) = binder_pos.get(&c.outer_slot) {
                            bind_deps.push((pos, c.name.clone()));
                        }
                    }
                }
            }
            let name = slots
                .iter()
                .find_map(|s| match &stmts[inner[s]] {
                    TypedStmt::Val { name: Some(n), .. } => Some(n.clone()),
                    _ => None,
                })
                .unwrap_or_default();
            FnUnit { slots: slots.clone(), name, min_pos: slots.iter().map(|s| inner[s]).min().unwrap(), fn_deps, bind_deps, span }
        })
        .collect();

    struct Sched<'a> {
        stmts: &'a [TypedStmt],
        inner: &'a HashMap<usize, usize>,
        units: &'a [FnUnit],
        done: Vec<bool>,
    }
    impl Sched<'_> {
        /// Lower unit `u` if everything it captures exists. With `force`, its earlier-lowered
        /// function dependencies are lowered first. Returns the name of a captured binding that is
        /// not yet initialised when `u` cannot be lowered.
        fn ensure(&mut self, u: usize, processed: usize, force: bool, builder: &mut FuncBuilder, ctx: &mut LowerCtx) -> Result<(), String> {
            if self.done[u] {
                return Ok(());
            }
            let unit = &self.units[u];
            if let Some((_, n)) = unit.bind_deps.iter().find(|(pos, _)| *pos >= processed) {
                return Err(n.clone());
            }
            for &d in &unit.fn_deps {
                if force {
                    self.ensure(d, processed, true, builder, ctx)?;
                } else if !self.done[d] {
                    return Err(String::new());
                }
            }
            self.lower(u, builder, ctx);
            Ok(())
        }

        fn lower(&mut self, u: usize, builder: &mut FuncBuilder, ctx: &mut LowerCtx) {
            if self.done[u] {
                return;
            }
            self.done[u] = true;
            let group: Vec<&TypedStmt> = self.units[u].slots.iter().map(|s| &self.stmts[self.inner[s]]).collect();
            if group.len() == 1 {
                lower_stmt(group[0], builder, ctx);
            } else {
                lower_fn_group(&group, builder, ctx);
            }
        }
    }

    let mut sched = Sched { stmts, inner, units: &units, done: vec![false; units.len()] };
    for (i, stmt) in stmts.iter().enumerate() {
        if builder.is_current_block_terminated() {
            return;
        }
        let is_fn_stmt = matches!(stmt, TypedStmt::Val { slot, value: TypedExpr::Function { .. }, .. } if inner.contains_key(slot));
        if !is_fn_stmt {
            let mut used: HashSet<usize> = HashSet::new();
            for_each_stmt_expr(stmt, &mut |e| expr_mentions(e, &mut used));
            let mut used_units: Vec<usize> = used.iter().filter_map(|s| unit_of_slot.get(s).copied()).collect();
            used_units.sort_unstable();
            for u in used_units {
                if let Err(binding) = sched.ensure(u, i, true, builder, ctx) {
                    crate::lower::push_lowering_error(lin_common::Diagnostic::error(
                        units[u].span,
                        format!(
                            "local function `{}` is used before `{}`, which it captures, is initialised",
                            units[u].name, binding
                        ),
                    ));
                    sched.lower(u, builder, ctx);
                }
            }
            lower_stmt(stmt, builder, ctx);
        }
        loop {
            let mut progressed = false;
            for u in 0..units.len() {
                if !sched.done[u] && units[u].min_pos <= i && sched.ensure(u, i + 1, false, builder, ctx).is_ok() {
                    progressed = true;
                }
            }
            if !progressed {
                break;
            }
        }
    }
    for u in 0..units.len() {
        let _ = sched.ensure(u, stmts.len(), true, builder, ctx);
    }
}

/// The type a nested record or record-array field is stored at, when a body specialised to the
/// caller's record layout reads it at its own declared type. The read builds a new value, so it is
/// lowered as a borrow at the stored type followed by an explicit conversion that owns its result.
fn differently_typed_record_field(object: &TypedExpr, field: &str, result_type: &Type) -> Option<Type> {
    let obj_ty = object.ty();
    let stored = Type::sealed_fields(&obj_ty)?.get(field)?.clone();
    // A raw sum node read as a boxed value is boxed: a new box, which the conversion owns.
    if crate::repr::sum_type_eligible(&stored)
        && !stored.is_sealed_tagged_field()
        && matches!(result_type, Type::TypeVar(_) | Type::Union(_))
        && !crate::repr::sum_type_eligible(result_type)
        && !is_nullable_sum(result_type)
    {
        return Some(stored);
    }
    let (from, to) = match (&stored, result_type) {
        (Type::Array(from), Type::Array(to)) => (from.as_ref(), to.as_ref()),
        (from, to) => (from, to),
    };
    (Type::sealed_fields(from)? != Type::sealed_fields(to)?).then_some(stored)
}

/// The element type an array stores when a read of it is typed as a narrower non-RC type (`xs[j]` after
/// `xs[j] != null`): the storage holds tagged union elements, so the read is made at that type and then
/// unwrapped, not decoded as a flat scalar.
fn narrowed_union_elem_read(object: &TypedExpr, result_type: &Type) -> Option<Type> {
    let Type::Array(elem) = object.ty() else { return None };
    if !matches!(elem.as_ref(), Type::Union(_)) || elem.as_ref() == result_type || is_rc_type(result_type) {
        return None;
    }
    Some(elem.as_ref().clone())
}

/// `V | Null`, what a map of a union `V` holds, when a read of it is typed as a union without `Null`
/// (`m[k]` after `m[k] != null`): the two are different representations, so the read is made at the
/// stored type and then converted.
fn narrowed_union_map_read(object: &TypedExpr, result_type: &Type) -> Option<Type> {
    let Type::Map { value, .. } = object.ty() else { return None };
    let Type::Union(read) = result_type else { return None };
    if !matches!(value.as_ref(), Type::Union(_)) || read.contains(&Type::Null) {
        return None;
    }
    Some(Type::flatten_union(vec![*value, Type::Null]))
}

fn convert_read(read: TypedExpr, from: Type, to: &Type) -> TypedExpr {
    let span = read.span();
    TypedExpr::Coerce { expr: Box::new(read), from, to: to.clone(), span }
}

fn for_each_stmt_expr(stmt: &TypedStmt, f: &mut dyn FnMut(&TypedExpr)) {
    crate::monomorphize::for_each_child_stmt(stmt, f);
}


/// The declared type of the list element or map value a store to `container[key]` writes.
fn slot_type<'a>(container: &'a Type, key: &TypedExpr) -> Option<&'a Type> {
    match container {
        Type::Map { value, .. } => Some(value),
        Type::Array(elem) => Some(elem),
        t if t.is_any_val() => Some(t),
        // A record with no packed layout is a map: its field is a slot of the field's type.
        Type::Object { fields, .. } if Type::sealed_fields(container).is_none() => match key {
            TypedExpr::StringLit(name, _, _) => fields.get(name),
            _ => None,
        },
        Type::FixedArray(elems) => match key {
            TypedExpr::IntLit(i, _, _) => elems.get(usize::try_from(*i).ok()?),
            _ => None,
        },
        Type::Union(members) => {
            let mut rest = members.iter().filter(|m| !matches!(m, Type::Null));
            match (rest.next(), rest.next()) {
                (Some(only), None) => slot_type(only, key),
                _ => None,
            }
        }
        _ => None,
    }
}

/// True when `holder[key]` is a field of a record held as a map (in any member of a union) and that field can hold
/// the record `val_ty` as it is. A record of another layout is not one: widening copies it.
fn map_held_field_takes_record(holder: &Type, key: &TypedExpr, val_ty: &Type) -> bool {
    let Some(fields) = Type::sealed_fields(val_ty) else { return false };
    let takes = |slot: &Type| slot.is_any_val() || Type::sealed_fields(slot).is_some_and(|slot| Type::same_layout(fields, slot));
    match holder {
        Type::Union(members) => members.iter().any(|member| map_held_field_takes_record(member, key, val_ty)),
        Type::Object { .. } => match slot_type(holder, key) {
            Some(Type::Union(members)) => members.iter().any(takes),
            Some(slot) => takes(slot),
            None => false,
        },
        _ => false,
    }
}

/// A tuple written into an element or field with a list type becomes that list first (spec 5.3).
fn tuple_entering_list(value: &TypedExpr, container: &Type, key: &TypedExpr) -> Option<TypedExpr> {
    let slot = slot_type(container, key).or_else(|| match (container, key) {
        (Type::Object { fields, .. }, TypedExpr::StringLit(name, _, _)) => fields.get(name),
        _ => None,
    })?;
    crate::monomorphize::tuple_as_list(value, slot)
}

/// A record stored into a slot of a union or `AnyVal` that holds it by pointer enters it first, as at any
/// other boundary: stored as it is, it would be copied into a map. So does one going into a
/// self-referencing record position of another layout, which is converted at every depth.
fn entering_slot(value: &TypedExpr, slot: &Type) -> Option<TypedExpr> {
    let from = value.ty();
    let shares = (slot.is_self_referencing_record() && crate::anon_safety::conversion_copies(&from, slot))
        || slot.union_keeps_record_packed(&from)
        || (slot.is_any_val() && Type::sealed_fields(&from).is_some())
        || (Type::sum_type_or_null(slot) && matches!(from, Type::Object { .. }));
    shares.then(|| TypedExpr::Coerce {
        expr: Box::new(value.clone()),
        from,
        to: slot.clone(),
        span: value.span(),
    })
}

/// A map slot of a record type takes a value of fewer fields, or of narrower ones, as a list slot does:
/// as a copy in the slot's layout, its omitted nullable fields null. Kept in the value's own shape, every
/// read of the slot would convert it again, and a write to what was read would be lost. Only a packed
/// record or a literal is copied: an open record read elsewhere may be shared with its holder.
fn record_entering_map_slot(value: &TypedExpr, slot: &Type) -> Option<TypedExpr> {
    let from = value.ty();
    let from_record = from.without_null().unwrap_or_else(|| from.clone());
    let target = slot.without_null().unwrap_or_else(|| slot.clone());
    let slot_fields = crate::repr::sealed_fields(&target)?;
    let literal = matches!(value, TypedExpr::MakeObject { .. });
    let narrower = |record: &Type| match record {
        Type::Object { fields, sealed, .. } if *sealed || literal => {
            !fields.is_empty()
                && fields.keys().all(|k| slot_fields.contains_key(k))
                && slot_fields.iter().all(|(k, t)| fields.contains_key(k) || lin_check::compat::is_compatible(&Type::Null, t))
                && !slot_takes_record(Some(&target), record)
        }
        _ => false,
    };
    // A join of several narrower records holds whichever it was given.
    let fits = match &from_record {
        Type::Union(members) => members.iter().all(narrower),
        record => narrower(record),
    };
    let to = if from == from_record { target } else { slot.clone() };
    fits.then(|| TypedExpr::Coerce { expr: Box::new(value.clone()), from, to, span: value.span() })
}

/// A literal stored into a tagged union slot is built as the union's node, so a read of the slot is that
/// node. A record read from elsewhere is left to the slot's own store.
pub(crate) fn literal_entering_slot(value: &TypedExpr, slot: &Type) -> Option<TypedExpr> {
    let literal = matches!(value, TypedExpr::MakeObject { .. }) && Type::sum_type_or_null(slot);
    literal.then(|| entering_slot(value, slot)).flatten()
}

/// Whether a boxed object or map slot of type `slot` can hold a record of type `vty` itself: a slot typed as an open
/// object, or a record of another layout, is read as a map.
fn slot_takes_record(slot: Option<&Type>, vty: &Type) -> bool {
    !slot.is_some_and(|s| match (crate::repr::sealed_fields(s), crate::repr::sealed_fields(vty)) {
        (Some(a), Some(b)) => a.len() != b.len() || !a.iter().all(|(k, t)| b.get(k).is_some_and(|u| stored(t).layout_eq(&stored(u)))),
        _ => matches!(s, Type::Object { .. }),
    })
}

/// `ty` as it is stored: a literal type, at any depth of a record, is held as its base type.
pub(crate) fn stored(ty: &Type) -> Type {
    match ty {
        Type::StrLit(_) => Type::Str,
        Type::Object { fields, sealed, name } => Type::Object {
            fields: fields.iter().map(|(k, t)| (k.clone(), stored(t))).collect(),
            sealed: *sealed,
            name: name.clone(),
        },
        _ => ty.int_lit_storage().unwrap_or_else(|| ty.clone()),
    }
}

/// The value a boxed object or map slot stores for `t`. A sealed record is boxed by pointer (`TAG_RECORD`) when
/// `by_pointer`, so the slot holds the same record (#291, #1204), and otherwise copied into a map.
fn record_into_boxed_slot(t: Temp, vty: &Type, by_pointer: bool, builder: &mut FuncBuilder) -> Temp {
    if !is_sealed_scalar_repr(vty) {
        return t;
    }
    let Type::Object { fields, .. } = vty else { unreachable!() };
    let to = if by_pointer { Type::TypeVar(u32::MAX) } else { Type::object(fields.clone().into()) };
    let dst = builder.alloc_temp(to.clone());
    builder.emit(Instruction::Coerce { dst, src: t, from_ty: vty.clone(), to_ty: to });
    dst
}
