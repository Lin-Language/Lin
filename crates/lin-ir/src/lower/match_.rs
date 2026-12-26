use std::borrow::Cow;
use super::*;

// -------------------------------------------------------------------------
// If lowering
// -------------------------------------------------------------------------

/// Lower a condition expression to an i1 Bool temp. A condition whose static type is not
/// already Bool (e.g. a call to an untyped `f: Function` predicate, which returns a boxed
/// AnyVal) is coerced — codegen lowers an AnyVal→Bool Coerce via lin_unbox_bool. Without this,
/// codegen's CondJump sees a non-i1 value and defaults the branch to `false`.
pub(crate) fn lower_cond_as_bool(cond: &TypedExpr, builder: &mut FuncBuilder, ctx: &mut LowerCtx) -> Temp {
    let t = lower_expr(cond, builder, ctx);
    let cond_ty = cond.ty();
    if matches!(cond_ty, Type::Bool) {
        t
    } else {
        let dst = builder.alloc_temp(Type::Bool);
        builder.emit(Instruction::Coerce {
            dst, src: t, from_ty: cond_ty, to_ty: Type::Bool,
        });
        dst
    }
}

pub(crate) fn lower_if(
    cond: &TypedExpr,
    then_br: &TypedExpr,
    else_br: &TypedExpr,
    result_type: &Type,
    builder: &mut FuncBuilder,
    ctx: &mut LowerCtx,
) -> Temp {
    let cond_temp = lower_cond_as_bool(cond, builder, ctx);

    let then_block = builder.alloc_block("if_then");
    let else_block = builder.alloc_block("if_else");
    let merge_block = builder.alloc_block("if_merge");

    // Tag the branch entry blocks with their source spans for coverage. The merge block
    // covers no distinct source region, so it stays None.
    builder.set_block_span(then_block, then_br.span());
    builder.set_block_span(else_block, else_br.span());

    builder.terminate(Terminator::CondJump {
        cond: cond_temp,
        then_block,
        else_block,
    });

    let result_dst = builder.alloc_temp(result_type.clone());

    // Each branch gets its own ownership scope so heap temps it allocates are released
    // at the end of *that branch* — not in the merge block, where only one branch's
    // temps are live (releasing the other branch's temps there frees undefined values).
    // `coerce_if_branch` produces a value the merge OWNS independently (cloning a borrowed
    // union/concrete that aliases an enclosing-scope value), so registering+releasing the
    // merge is always balanced — no borrowed-box double-free (the historic reason a union
    // merge was left unowned: e.g. minBy's reducer `if x[0] < acc[0] then x else acc` over
    // params — now those params are cloned into a fresh +1).
    // We collect (value_temp, predecessor_block) for a Phi in the merge block, recording
    // the ACTUAL predecessor (the block current at the end of the branch, which may differ
    // from the branch entry if the branch contained nested control flow).
    let mut incomings: Vec<(Temp, BlockId)> = Vec::new();

    // Snapshot the plain SSA var-slot → temp map BEFORE the branches. A `var` mutated inside a
    // branch (`LocalSet` for a plain SSA-temp slot, line ~1853) just rebinds `slots[slot]` to a
    // NEW temp that is only defined inside that branch's block. Without merging, a read of the
    // slot AFTER the join sees either a temp that doesn't dominate the merge (SSA violation) or
    // the wrong branch's value — the closure-local-var-in-if bug. We record per-branch which
    // slots were rebound, then emit join phis below (mirroring the if-result phi). Cells and
    // global vars are NOT in this set: their `slots` entry is a stable cell pointer / they read
    // through GlobalValGet, so reassignment is already visible across the join.
    let pre_slots = builder.plain_var_slot_snapshot(ctx);

    // --- then branch ---
    builder.switch_to(then_block);
    // UNBOXED SUM TYPE: a sum-eligible object LITERAL branch flowing into a sum-typed `if` result
    // is constructed DIRECTLY as a SumNode (skip the build-boxed-then-project round-trip). When it
    // fires, the branch value already carries the sum type, so `coerce_if_branch` sees value_ty ==
    // result_type and just transfers the owned +1 (no re-coercion).
    let lit_target = sum_literal_target(result_type);
    let (then_raw, then_eff_ty) = match lit_target.as_ref().and_then(|lt| try_lower_sum_literal(then_br, lt, builder, ctx)) {
        Some(t) => (t, lit_target.clone().unwrap()),
        None => (lower_expr(then_br, builder, ctx), then_br.ty()),
    };
    let mut then_reassigned: Vec<(usize, Temp)> = Vec::new();
    let mut then_pred = builder.current_block;
    let then_live = if !builder.is_current_block_terminated() {
        let then_val = coerce_if_branch(then_raw, &then_eff_ty, result_type, builder);
        then_reassigned = builder.collect_reassigned_slots(&pre_slots, ctx);
        then_pred = builder.current_block;
        incomings.push((then_val, builder.current_block));
        builder.terminate(Terminator::Jump(merge_block));
        true
    } else {
        false
    };
    // Restore the slot map to its pre-if state so the else branch sees the ORIGINAL slot temps,
    // not the then-branch's rebindings (each branch must lower against the pre-if values).
    builder.restore_plain_var_slots(&pre_slots, ctx);

    // --- else branch ---
    builder.switch_to(else_block);
    let (else_raw, else_eff_ty) = match lit_target.as_ref().and_then(|lt| try_lower_sum_literal(else_br, lt, builder, ctx)) {
        Some(t) => (t, lit_target.clone().unwrap()),
        None => {
            // UNBOXED SUM TYPE (nested-if sum-type homogenization): when the outer `result_type`
            // is a sum union AND the else branch is itself an `if` expression whose result type is
            // ALSO a sum union (but a different/narrower sub-union), lower the inner if with the
            // OUTER `result_type` so every SumNode construction in the chain uses the same sum
            // type descriptor. Without this, the inner if's MakeObjects seed a different
            // `Packed(SumNode{sub_union})` from the outer then-branch's `Packed(SumNode{outer})`,
            // and the carry-class join of the two different SumNode seeds produces `Boxed(Opaque)`.
            // Codegen then takes the boxed LinMap path for construction but the Coerce at the
            // function return treats the union phi as a TaggedVal* → segfault.
            //
            // Propagating the outer type is sound: every sub-union variant IS a valid variant of
            // the outer sum type (the type checker verified compatibility in check_branch_against),
            // so `try_lower_sum_literal` with the outer type correctly identifies each inner literal's
            // discriminant and constructs a properly-tagged SumNode.
            if crate::repr::sum_type_eligible(result_type) {
                if let TypedExpr::If { cond: inner_cond, then_br: inner_then, else_br: inner_else, result_type: inner_result_type, .. } = else_br {
                    if crate::repr::sum_type_eligible(inner_result_type) && inner_result_type != result_type {
                        let inner = lower_if(inner_cond, inner_then, inner_else, result_type, builder, ctx);
                        (inner, result_type.clone())
                    } else {
                        (lower_expr(else_br, builder, ctx), else_br.ty())
                    }
                } else {
                    (lower_expr(else_br, builder, ctx), else_br.ty())
                }
            } else {
                (lower_expr(else_br, builder, ctx), else_br.ty())
            }
        }
    };
    let mut else_reassigned: Vec<(usize, Temp)> = Vec::new();
    let mut else_pred = builder.current_block;
    let else_live = if !builder.is_current_block_terminated() {
        let else_val = coerce_if_branch(else_raw, &else_eff_ty, result_type, builder);
        else_reassigned = builder.collect_reassigned_slots(&pre_slots, ctx);
        else_pred = builder.current_block;
        incomings.push((else_val, builder.current_block));
        builder.terminate(Terminator::Jump(merge_block));
        true
    } else {
        false
    };
    builder.restore_plain_var_slots(&pre_slots, ctx);

    builder.switch_to(merge_block);

    // Merge any plain `var` slot mutated in a branch with a join phi (the slot now reads the phi
    // result after the if). For each slot reassigned in EITHER branch, the incoming value is the
    // branch's rebound temp if it reassigned, otherwise the pre-if temp (the value flowing in
    // unchanged on that edge). Exactly one phi incoming reference is live at runtime, so the phi
    // result holds a single +1 the enclosing scope owns; we drop the per-branch and pre-if
    // registrations and register the phi result once to keep ownership balanced.
    merge_var_slots(
        builder,
        &pre_slots,
        &then_reassigned,
        if then_live { Some(then_pred) } else { None },
        &else_reassigned,
        if else_live { Some(else_pred) } else { None },
    );

    // Merge the per-branch results with a Phi. (A plain Copy into a shared temp is wrong:
    // the single-pass codegen would let the last-compiled branch's value win for both paths.)
    builder.emit(Instruction::Phi {
        dst: result_dst,
        ty: result_type.clone(),
        incomings,
    });
    result_dst
}

/// After both branches of an `if` have jumped to `merge_block`, reconcile any plain SSA `var`
/// slot that was reassigned in at least one branch by emitting a join phi. `pre_slots` is the
/// (slot, temp, type) snapshot taken before the branches; `*_reassigned` are the slots each branch
/// rebound (slot → branch-local temp). `*_pred` is the actual predecessor block at the end of the
/// branch (it may differ from the branch entry if the branch had nested control flow), or None if
/// that branch diverged (no edge into the merge — its slot values are unreachable there).
pub(crate) fn merge_var_slots(
    builder: &mut FuncBuilder,
    pre_slots: &[(usize, Temp, Type)],
    then_reassigned: &[(usize, Temp)],
    then_pred: Option<BlockId>,
    else_reassigned: &[(usize, Temp)],
    else_pred: Option<BlockId>,
) {
    merge_var_slots_n(
        builder,
        pre_slots,
        &[(then_reassigned.to_vec(), then_pred), (else_reassigned.to_vec(), else_pred)],
    );
}

/// N-ary form of `merge_var_slots`: one `(reassigned slots, live predecessor)` entry per branch
/// (`if` has two, `match` one per arm). A branch whose predecessor is `None` diverged and
/// contributes no edge.
pub(crate) fn merge_var_slots_n(
    builder: &mut FuncBuilder,
    pre_slots: &[(usize, Temp, Type)],
    branches: &[(Vec<(usize, Temp)>, Option<BlockId>)],
) {
    use std::collections::HashSet;
    let mut changed: HashSet<usize> = HashSet::new();
    for (re, pred) in branches {
        if pred.is_some() {
            for (s, _) in re {
                changed.insert(*s);
            }
        }
    }
    if changed.is_empty() {
        return;
    }
    let maps: Vec<std::collections::HashMap<usize, Temp>> =
        branches.iter().map(|(re, _)| re.iter().copied().collect()).collect();
    for (slot, pre_temp, ty) in pre_slots {
        if !changed.contains(slot) {
            continue;
        }
        // Build the phi incomings: the rebound temp on a branch that reassigned, the pre-branch
        // temp on a branch that left the slot alone. Diverged branches contribute no edge.
        let mut incomings: Vec<(Temp, BlockId)> = Vec::new();
        for (i, (_, pred)) in branches.iter().enumerate() {
            if let Some(p) = pred {
                incomings.push((maps[i].get(slot).copied().unwrap_or(*pre_temp), *p));
            }
        }
        let phi_dst = builder.alloc_temp(ty.clone());
        builder.emit(Instruction::Phi { dst: phi_dst, ty: ty.clone(), incomings });
        builder.slots.insert(*slot, phi_dst);
    }
}

/// Lower a short-circuiting `&&` / `||` (spec §8) as branch + merge + Phi, so the RHS is
/// only evaluated on the path that needs it.
///
/// - `a && b`: eval a; if a then eval b else `false`; phi.
/// - `a || b`: eval a; if a then `true`  else eval b; phi.
///
/// The RHS is lowered INSIDE the conditionally-executed block (its own ownership scope), so any
/// owned temps it allocates are released there and are only ever created on the taken path —
/// exactly as lower_if handles a branch arm. Both operands are booleans (scalars), so the result
/// is RC-trivial.
pub(crate) fn lower_short_circuit(
    left: &TypedExpr,
    op: BinOp,
    right: &TypedExpr,
    _result_type: &Type,
    builder: &mut FuncBuilder,
    ctx: &mut LowerCtx,
) -> Temp {
    let lhs = lower_cond_as_bool(left, builder, ctx);

    // The block that evaluates the RHS, and the block that short-circuits to a constant.
    let rhs_block = builder.alloc_block(if matches!(op, BinOp::And) { "and_rhs" } else { "or_rhs" });
    let short_block = builder.alloc_block(if matches!(op, BinOp::And) { "and_short" } else { "or_short" });
    let merge_block = builder.alloc_block("sc_merge");
    builder.set_block_span(rhs_block, right.span());

    // For `&&`, the RHS is evaluated when the LHS is true; for `||`, when the LHS is false.
    let (then_block, else_block) = match op {
        BinOp::And => (rhs_block, short_block),
        BinOp::Or => (short_block, rhs_block),
        _ => unreachable!("lower_short_circuit only handles And/Or"),
    };
    builder.terminate(Terminator::CondJump {
        cond: lhs,
        then_block,
        else_block,
    });

    let result_dst = builder.alloc_temp(Type::Bool);
    let mut incomings: Vec<(Temp, BlockId)> = Vec::new();

    // A plain `var` reassigned inside the RHS is rebound only on the RHS edge, so it needs a join
    // phi against the short-circuit edge, exactly as for an `if` branch.
    let pre_slots = builder.plain_var_slot_snapshot(ctx);

    // --- RHS block: evaluate the right operand (its own ownership scope) ---
    builder.switch_to(rhs_block);
    let rhs_raw = lower_cond_as_bool(right, builder, ctx);
    let mut rhs_reassigned: Vec<(usize, Temp)> = Vec::new();
    let mut rhs_pred = None;
    if !builder.is_current_block_terminated() {
        rhs_reassigned = builder.collect_reassigned_slots(&pre_slots, ctx);
        rhs_pred = Some(builder.current_block);
        // rhs is a Bool scalar; keep it across the scope pop (nothing to release for a bool).
        incomings.push((rhs_raw, builder.current_block));
        builder.terminate(Terminator::Jump(merge_block));
    }
    builder.restore_plain_var_slots(&pre_slots, ctx);

    // --- short-circuit block: yield the constant that the LHS already determined ---
    builder.switch_to(short_block);
    // `false && _` → false; `true || _` → true.
    let short_val = builder.const_temp(Const::Bool(matches!(op, BinOp::Or)));
    incomings.push((short_val, builder.current_block));
    let short_pred = builder.current_block;
    builder.terminate(Terminator::Jump(merge_block));

    builder.switch_to(merge_block);
    merge_var_slots(builder, &pre_slots, &rhs_reassigned, rhs_pred, &[], Some(short_pred));
    builder.emit(Instruction::Phi {
        dst: result_dst,
        ty: Type::Bool,
        incomings,
    });
    result_dst
}

// -------------------------------------------------------------------------
// Union-variant discrimination (perf, closed-concrete-union fast path)
//
// `is V` over an object type normally lowers to a RECURSIVE `MatchesSchema`
// runtime call that re-validates every field of V (and nested types). That is
// REDUNDANT precisely when the scrutinee's STATIC TYPE is a *closed concrete
// union* — `Type::Union(variants)` (optionally with Null) where every non-Null
// variant resolves to a concrete `Type::Object` containing NO TypeVar/AnyVal
// anywhere. In that case the value is already type-guaranteed to conform to
// exactly one variant, so `is V` only needs to DISTINGUISH V from its siblings,
// not re-validate V's fields.
//
// SOUNDNESS: this is sound IFF the scrutinee really is such a closed concrete
// union. For `AnyVal`/`TypeVar`/any-typevar/open-or-non-object unions, the full
// `MatchesSchema` is mandatory (ADR-029 narrowing depends on it). When in doubt
// we return `None` and the caller emits the existing `MatchesSchema`.
// -------------------------------------------------------------------------

/// A proven-minimal discriminator that uniquely selects a target variant among
/// the sibling variants of a closed concrete union.
///
/// NOTE: ONLY a `StrLit` value comparison is sound here. Field-PRESENCE is NOT,
/// because Lin objects are structurally width-subtyped: a value conforming to a
/// SIBLING variant may legally carry the discriminating field as an EXTRA field
/// (verified: a `{kind,op,left,right,value}` literal type-checks as the BinOp
/// variant of `Num | BinOp`). Presence-of-`value` would then misclassify that
/// BinOp value as Num and the narrowed arm would read its `value` at the wrong
/// type — the exact silent-wrong-field-read the recursive `MatchesSchema` exists
/// to prevent. A StrLit discriminant forces the variants to be genuinely DISJOINT
/// (no value can carry two distinct StrLit values at the same key), so a value in
/// the union with `key == value` cannot inhabit any sibling — making the cheap
/// equality test exactly equivalent to the recursive validation. See report.
pub enum Discriminator {
    /// `scrut[key] == value` — the target's `key` field is a `StrLit(value)` and
    /// every sibling's `key` is a StrLit with a DISTINCT value.
    StrLit { key: String, value: String },
}

/// Resolve a (possibly `Named`) type to its concrete `Object` field map using
/// the resolved `named_defs` bodies carried by `TypeCheckDeep`. Returns `None`
/// for any non-object, or a Named not in `named_defs`.
pub(crate) fn resolve_object_fields<'a>(
    ty: &'a Type,
    named_defs: &'a [(String, Type)],
) -> Option<&'a indexmap::IndexMap<String, Type>> {
    resolve_object_fields_bounded(ty, named_defs, 0)
}

pub(crate) fn resolve_object_fields_bounded<'a>(
    ty: &'a Type,
    named_defs: &'a [(String, Type)],
    depth: usize,
) -> Option<&'a indexmap::IndexMap<String, Type>> {
    // A bare alias chain `A = B = …` is finite; cap depth to defend against a
    // pathological cyclic alias (`A = B; B = A`) rather than recursing forever.
    if depth > 64 {
        return None;
    }
    match ty {
        Type::Object { fields, .. } => Some(fields),
        Type::Named(n) => {
            let body = &named_defs.iter().find(|(k, _)| k == n)?.1;
            resolve_object_fields_bounded(body, named_defs, depth + 1)
        }
        _ => None,
    }
}

/// Unfold a `Named` alias chain to the type it points at (typically a `Union`),
/// using the resolved `named_defs` bodies. Returns the input unchanged for any
/// non-`Named` type or an unresolvable/cyclic `Named`. Bounded against alias
/// cycles.
pub(crate) fn resolve_union_alias<'a>(ty: &'a Type, named_defs: &'a [(String, Type)], depth: usize) -> &'a Type {
    if depth > 64 {
        return ty;
    }
    match ty {
        Type::Named(n) => match named_defs.iter().find(|(k, _)| k == n) {
            Some((_, body)) => resolve_union_alias(body, named_defs, depth + 1),
            None => ty,
        },
        _ => ty,
    }
}

/// Resolve `ty` through `Named` bodies for a contains-type-var check. Returns
/// `true` if the resolved type contains any TypeVar/AnyVal (so NOT fast-path-safe),
/// or references a `Named` we cannot resolve (conservative). `seen` guards against
/// cyclic recursive types (e.g. `Expr = Num | Add` where `Add` references `Expr`):
/// a `Named` already on the resolution stack is a safe cycle, not a TypeVar.
pub(crate) fn variant_has_type_var(ty: &Type, named_defs: &[(String, Type)], seen: &mut Vec<String>) -> bool {
    match ty {
        Type::Named(n) => {
            if seen.contains(n) {
                // Cyclic recursive reference — already being resolved; not a TypeVar.
                return false;
            }
            match named_defs.iter().find(|(k, _)| k == n) {
                Some((_, body)) => {
                    seen.push(n.clone());
                    let r = variant_has_type_var(body, named_defs, seen);
                    seen.pop();
                    r
                }
                // A Named we couldn't resolve — be conservative.
                None => true,
            }
        }
        Type::Object { fields, .. } => fields.values().any(|t| variant_has_type_var(t, named_defs, seen)),
        Type::Array(inner) | Type::Iterator(inner) | Type::Stream(inner) => {
            variant_has_type_var(inner, named_defs, seen)
        }
        Type::FixedArray(elems) => elems.iter().any(|t| variant_has_type_var(t, named_defs, seen)),
        Type::Union(vs) => vs.iter().any(|t| variant_has_type_var(t, named_defs, seen)),
        Type::Function { params, ret, .. } => {
            params.iter().any(|t| variant_has_type_var(t, named_defs, seen))
                || variant_has_type_var(ret, named_defs, seen)
        }
        Type::TypeVar(_) => true,
        _ => false,
    }
}

/// Decide whether `is target` over a scrutinee of static type `scrut_ty` may use
/// the cheap discriminator fast path, and if so which discriminator. Returns
/// `None` (→ caller emits `MatchesSchema`) whenever the fast path is not PROVEN
/// sound or no single-field-class discriminator uniquely selects `target`.
pub(crate) fn union_discriminator(
    scrut_ty: &Type,
    target: &Type,
    named_defs: &[(String, Type)],
) -> Option<Discriminator> {
    // The scrutinee must be a (closed) union — possibly behind a `Named` alias
    // (e.g. `type Ast = Num | BinOp`; `e: Ast` carries `Type::Named("Ast")`).
    // Unfold the alias through `named_defs` to find the underlying union.
    let resolved_scrut = resolve_union_alias(scrut_ty, named_defs, 0);
    // Strip a Null member.
    let variants: Vec<&Type> = match resolved_scrut {
        Type::Union(vs) => vs.iter().filter(|v| !matches!(v, Type::Null)).collect(),
        _ => return None,
    };
    if variants.len() < 2 {
        return None;
    }
    // EVERY non-Null variant must resolve to a concrete object with no TypeVar.
    let mut resolved: Vec<&indexmap::IndexMap<String, Type>> = Vec::with_capacity(variants.len());
    for v in &variants {
        if variant_has_type_var(v, named_defs, &mut Vec::new()) {
            return None;
        }
        match resolve_object_fields(v, named_defs) {
            Some(fields) if !fields.is_empty() => resolved.push(fields),
            // A non-object variant (or empty object) means we cannot prove the
            // value already conforms to an object-shaped variant → keep full.
            _ => return None,
        }
    }
    // The target must be a concrete object.
    if variant_has_type_var(target, named_defs, &mut Vec::new()) {
        return None;
    }
    let target_fields = resolve_object_fields(target, named_defs)?;

    // The ONLY sound discriminator: a field F where the target's F is a `StrLit`
    // and EVERY variant of the union carries F as a `StrLit`, with EXACTLY ONE
    // variant's F equal to the target's value (the rest distinct). Requiring a
    // distinct StrLit on every variant at F makes the variants genuinely disjoint
    // there, so `scrut[F] == tval` ⇔ "conforms to the target". (This is identified
    // purely by the discriminant VALUES, independent of how the variants' other
    // fields are represented — `Named("Expr")` vs an expanded `Union` for a
    // recursive type — so a recursive AST union is handled correctly.)
    //
    // NOTE: field-PRESENCE is deliberately NOT a discriminator here: Lin objects
    // are structurally width-subtyped, so a value conforming to a sibling variant
    // may legally carry the discriminating field as an EXTRA field, which would
    // misclassify it. Only a value-equality on a StrLit field is sound.
    'keys: for (key, tty) in target_fields.iter() {
        let Type::StrLit(tval) = tty else { continue };
        let mut eq_count = 0usize;
        for var in &resolved {
            match var.get(key) {
                Some(Type::StrLit(sval)) => {
                    if sval == tval {
                        eq_count += 1;
                    }
                }
                // A variant lacks the key, or carries a non-StrLit (base String)
                // there: `scrut[key] == tval` is not provably exclusive of it.
                _ => continue 'keys,
            }
        }
        if eq_count == 1 {
            // The tag picks the one variant the value can be. That answers the test only if the
            // target takes everything such a value may hold.
            let selected = resolved.iter().find(|var| var.get(key) == Some(tty))?;
            return lin_check::exhaustiveness::takes_every_value(target_fields, selected, named_defs, false)
                .then(|| Discriminator::StrLit { key: key.clone(), value: tval.clone() });
        }
    }

    // No SOUND discriminator. Fall back to the full recursive `MatchesSchema`.
    None
}

/// Whether an `is <Named>` (TypeCheckDeep) test of a raw (non-nullable) `SumNode` scrutinee reaches
/// the schema walk, which needs a boxed copy of the node. Mirrors the TypeCheckDeep arm of
/// `lower_match_pattern` exactly: a map target the scrutinee statically is passes without a test, a
/// discriminator reads the raw node, and everything else (including a map target, #491 review) walks.
pub(crate) fn sum_deep_test_needs_box(scrut_ty: &Type, target: &Type, named_defs: &[(String, Type)]) -> bool {
    if matches!(target, Type::Map { .. }) && is_definitely_subtype(scrut_ty, target) {
        return false;
    }
    !is_whole_nullable_sum(scrut_ty, target) && union_discriminator(scrut_ty, target, named_defs).is_none()
}

/// `target` is exactly the sum left once `Null` is taken from `scrut_ty`.
pub(crate) fn is_whole_nullable_sum(scrut_ty: &Type, target: &Type) -> bool {
    crate::repr::nullable_sum(scrut_ty).as_ref() == Some(target)
}

/// `val` as the schema walk reads it: a `TaggedVal*`. A temp can be held as a raw pointer (a record,
/// a list, a map) whatever union its static type at the test is, so this goes by how it is held.
pub(crate) fn boxed_for_walk(val: Temp, builder: &mut FuncBuilder) -> Temp {
    match builder.temp_types.get(&val).cloned() {
        Some(held) => box_to_json(val, &held, builder),
        None => val,
    }
}

/// The record types among the members of a small union (`HasDesc::layouts`).
fn record_layouts(ty: &Type, named_defs: &[(String, Type)]) -> Vec<Type> {
    let mut members = Vec::new();
    if !super::member_test::members(ty, named_defs, 0, &mut members) || !(2..=8).contains(&members.len()) {
        return Vec::new();
    }
    members.into_iter().filter(|m| matches!(m, Type::Object { .. })).collect()
}

/// The layouts a discriminator test is answered from: those of a union whose values are records by membership.
fn membership_layouts(ty: &Type) -> Vec<Type> {
    let layouts = record_layouts(ty, &[]);
    if layouts.iter().any(Type::is_record_by_union_membership) { layouts } else { Vec::new() }
}

/// Emit the IR for a chosen `Discriminator` over the boxed scrutinee `scrut`,
/// returning the Bool result temp. Reuses the existing `Index`+`Eq` machinery —
/// no new instructions.
pub(crate) fn emit_discriminator(
    disc: &Discriminator,
    scrut: Temp,
    scrut_ty: &Type,
    builder: &mut FuncBuilder,
) -> Temp {
    match disc {
        Discriminator::StrLit { key, value } => {
            // UNBOXED SUM TYPE (unboxed-sumtype Stage 1): when the scrutinee's static type is a
            // Stage-1-eligible sum type, it is physically a `SumNode` (the seed). Replace the boxed
            // `scrut[disc] == "value"` (materialize + object_get + string-eq) with a single inline-tag
            // compare (`SumTagEq`) — the O(1) dispatch the unboxed representation exists for. The
            // resolved scrutinee type may be behind a `Named` alias; `crate::repr::sum_type_eligible`
            // only matches a bare `Union`, so unfold one level via the discriminator's own key check.
            let scrut_is_raw_ns = is_nullable_sum(scrut_ty)
                && builder.temp_types.get(&scrut).is_some_and(is_nullable_sum);
            let sum_view = if crate::repr::sum_type_eligible(scrut_ty) {
                Some(scrut_ty.clone())
            } else if scrut_is_raw_ns {
                // PERFORMANCE.md § Nullable sums: a raw `S | Null` scrutinee — codegen null-guards the tag compare.
                crate::repr::nullable_sum(scrut_ty)
            } else {
                None
            };
            if let Some(sum_ty) = sum_view {
                let dst = builder.alloc_temp(Type::Bool);
                builder.emit(Instruction::SumTagEq {
                    dst,
                    val: scrut,
                    sum_ty,
                    disc_value: value.clone(),
                });
                return dst;
            }
            // Borrowed: the field is compared where it is, so no box of it is made.
            let dst = builder.alloc_temp(Type::Bool);
            builder.emit(Instruction::HasPattern {
                dst,
                val: scrut,
                pattern: HasDesc {
                    required_fields: vec![],
                    require_object: false,
                    str_fields: vec![(key.clone(), value.clone())],
                    string_fields: vec![],
                    by_type: false,
                    layouts: membership_layouts(scrut_ty),
                },
            });
            dst
        }
    }
}

// -------------------------------------------------------------------------
// Match lowering
// -------------------------------------------------------------------------

/// True when a value of this type is held in a raw LLVM scalar register (int / float / i1) —
/// never a boxed `TaggedVal*`. Two such temps compare with a native `icmp`/`fcmp`; codegen's
/// `compile_binary_op_values` reconciles differing widths.
fn is_native_eq_scalar(ty: &Type) -> bool {
    matches!(
        ty,
        Type::Bool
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
    )
}

/// The runtime integer slot `(bit width, signed)` a value of this type occupies, or `None` for
/// non-integer types. `IntLit` is `Int32` at runtime (see its variant docs), so it reports the
/// i32 slot rather than a width of its own.
fn int_slot(ty: &Type) -> Option<(u32, bool)> {
    match ty {
        Type::Int8 => Some((8, true)),
        Type::Int16 => Some((16, true)),
        Type::Int32 => Some((32, true)),
        Type::IntLit(_) => ty.int_lit_storage().and_then(|t| int_slot(&t)),
        Type::Int64 => Some((64, true)),
        Type::UInt8 => Some((8, false)),
        Type::UInt16 => Some((16, false)),
        Type::UInt32 => Some((32, false)),
        Type::UInt64 => Some((64, false)),
        _ => None,
    }
}

/// Whether the integer `v` is exactly representable in the `(bits, signed)` slot.
fn int_value_fits(v: i64, (bits, signed): (u32, bool)) -> bool {
    let v = v as i128;
    if signed {
        v >= -(1i128 << (bits - 1)) && v < (1i128 << (bits - 1))
    } else {
        v >= 0 && v < (1i128 << bits)
    }
}

/// True when a native `Eq` between a scalar scrutinee of `scrut_ty` and the scalar literal
/// `lit` gives the SAME answer as the boxed `lin_tagged_eq` path it replaces.
///
/// The native path first `Coerce`s the literal to the scrutinee's type, so it is valid exactly
/// when that coercion is VALUE-PRESERVING for THIS literal. A lossy coercion silently turns a
/// non-equal pair into an equal one — every case rejected below is a real miscompile, not
/// caution. The check is on the literal's VALUE, not its type: the checker types a bare pattern
/// literal as `Int32`/`Float64` regardless of the scrutinee, so a width comparison alone would
/// both admit `is 300` against a `UInt8` (truncates to 44) and reject the whole hot path.
///
///  * CROSS-FAMILY, e.g. an `Int64` scrutinee against the float literal `1.5`. The coerce
///    truncates toward zero, so `1 == 1.5` would answer TRUE. Spec §3.4 makes cross-numeric
///    equality compare by VALUE, which `lin_tagged_eq` does correctly — so int/float pairs stay
///    boxed. (Comparing in the float domain instead is not a fix: `Float64` cannot represent
///    every `Int64` above 2^53.)
///  * INT NARROWING, e.g. a `UInt8` scrutinee against the literal `300`. The truncation wraps
///    to 44, so a scrutinee holding 44 would answer TRUE. `is 255` against the same scrutinee
///    is fine and stays on the fast path — hence the per-value check.
///  * FLOAT NARROWING, e.g. a `Float32` scrutinee against the `Float64` literal `0.1`. `fptrunc`
///    rounds the literal to f32, so `0.1f32 == 0.1f64` would answer TRUE; the tagged path widens
///    the scrutinee to f64 instead and correctly answers FALSE. A literal that round-trips
///    through f32 exactly (`0.5`) is unaffected and stays on the fast path.
///
/// `Bool` stays segregated from the numeric families for the same reason: an i1-vs-iN compare
/// needs a width extension whose meaning (`true == 1`) the checker never sanctions anyway.
fn native_eq_lit(scrut_ty: &Type, lit: &TypedExpr) -> bool {
    match lit {
        TypedExpr::BoolLit(..) => matches!(scrut_ty, Type::Bool),
        TypedExpr::StringLit(..) => matches!(scrut_ty, Type::Str),
        TypedExpr::IntLit(v, ..) => {
            int_slot(scrut_ty).is_some_and(|slot| int_value_fits(*v, slot))
        }
        TypedExpr::FloatLit(v, lit_ty, _) => match scrut_ty {
            // fpext (or no coercion at all) is exact. A `Float32`-typed literal is excluded
            // only because it has already been rounded once and is not worth reasoning about.
            Type::Float64 => !matches!(lit_ty, Type::Float32),
            // fptrunc is exact for this literal iff it round-trips through f32.
            Type::Float32 => (*v as f32) as f64 == *v,
            _ => false,
        },
        _ => false,
    }
}

/// Whether the scrutinee must be boxed to a `TaggedVal*` before the arm tests run.
///
/// Tag-dispatching patterns (`is T`, `is <Name>`, object/array shapes, `has { .. }`) read a
/// runtime tag byte off the box, so they need one. But a SCALAR scrutinee (`Int*`/`UInt*`/
/// `Float*`/`Bool`) tested only by scalar LITERAL arms (`is 0`, `is 1`, `else`) does not:
/// literal patterns match by VALUE, and two raw scalars compare with a native `icmp`. A `String`
/// tested only by string literals likewise compares as `==` does.
///
/// Boxing them is what made the integer-literal-union enum idiom (`type W = 0 | 1 | 2`,
/// `stdlib/datetime.lin`'s `Weekday`) expensive: one heap `lin_box_*` for the scrutinee, one
/// more per literal arm, and an opaque `lin_tagged_eq` runtime call per arm — none of which
/// LLVM can see through. The decision is driven ONLY by the scrutinee's own type and the arm
/// patterns; the match's RESULT type (the literal union) is irrelevant to how dispatch happens.
fn scrutinee_needs_boxing(scrut_ty: &Type, arms: &[TypedMatchArm]) -> bool {
    if !is_native_eq_scalar(scrut_ty) && !matches!(scrut_ty, Type::Str) {
        return true;
    }
    !arms.iter().all(|arm| match &arm.pattern {
        TypedMatchPattern::Else => true,
        TypedMatchPattern::Is(TypedPattern::Literal(lit)) => native_eq_lit(scrut_ty, lit),
        TypedMatchPattern::Is(TypedPattern::Wildcard(_)) => true,
        // `is n` / `is n when …` over a scalar binds the raw scalar directly (the `Bind` arm of
        // `lower_typed_pattern_bindings`). Require an IDENTICAL binding type: `Bind` is a plain
        // alias with no width/representation coercion, so a narrower binding type would alias an
        // i64 register into an i32 slot.
        TypedMatchPattern::Is(TypedPattern::Binding(_, ty, _)) => ty == scrut_ty,
        _ => false,
    })
}

/// The type a sum object LITERAL is built against when it flows into `result_type`: the sum itself,
/// or `S` for an PERFORMANCE.md § Nullable sums `S | Null` result (the literal is a non-null node).
pub(crate) fn sum_literal_target(result_type: &Type) -> Option<Type> {
    if crate::repr::sum_type_eligible(result_type) {
        Some(result_type.clone())
    } else {
        crate::repr::nullable_sum(result_type)
    }
}

/// PERFORMANCE.md § Nullable sums: whether a match arm over a raw `S | Null` scrutinee is served without boxing it — a
/// catch-all, an `is Null` pointer test, or an `is Variant` with a sound tag discriminator.
fn ns_arm_is_raw(pattern: &TypedMatchPattern, scrut_ty: &Type) -> bool {
    match pattern {
        TypedMatchPattern::Else => true,
        TypedMatchPattern::Is(TypedPattern::Wildcard(_)) => true,
        TypedMatchPattern::Is(TypedPattern::Binding(_, ty, _)) => ty == scrut_ty,
        TypedMatchPattern::Is(TypedPattern::TypeCheck(Type::Null, _) | TypedPattern::TypeCheckDeep(Type::Null, _, _)) => true,
        TypedMatchPattern::Is(TypedPattern::TypeCheckDeep(target, named_defs, _)) => {
            is_whole_nullable_sum(scrut_ty, target) || union_discriminator(scrut_ty, target, named_defs).is_some()
        }
        TypedMatchPattern::Is(TypedPattern::TypeCheck(target, _)) => is_whole_nullable_sum(scrut_ty, target),
        // An object pattern materialises the node for its own test (`lower_object_pattern_test`) and
        // binds by offset from the raw node, as over a plain sum. Boxing the scrutinee instead bound
        // each recursive child as a box typed as the sum (#567: a box read as a `*SumNode`).
        // A `...rest` (at any depth) builds its map from a box: keep the boxed scrutinee for it.
        TypedMatchPattern::Is(p @ TypedPattern::Object { .. }) | TypedMatchPattern::Has(p @ TypedPattern::Object { .. }) => !pattern_has_object_rest(p),
        _ => false,
    }
}

/// Whether an object `...rest` occurs anywhere in `p` (its own, or a nested object/array sub-pattern's).
fn pattern_has_object_rest(p: &TypedPattern) -> bool {
    match p {
        TypedPattern::Object { fields, rest, .. } => {
            rest.is_some() || fields.iter().any(|f| f.type_test.as_deref().is_some_and(pattern_has_object_rest))
        }
        TypedPattern::Array { elements, .. } => elements.iter().any(pattern_has_object_rest),
        _ => false,
    }
}

/// True when `scrut_ty` is a nullable sealed record (`R | Null`, resolved or the self-recursive
/// `Named | Null` form) and `target` is exactly its inner record `R`: since a non-null value of the
/// scrutinee is statically an `R`, `is R` is just a non-null test (and `is Null` a null test), with
/// no schema walk (#187: the deep `MatchesSchema` of a recursive list was O(n) per step).
fn nr_target_is_inner(scrut_ty: &Type, target: &Type, named_defs: &[(String, Type)]) -> bool {
    if let Some(inner) = crate::repr::nullable_sealed_record(scrut_ty) {
        return match target {
            Type::Object { fields, .. } => **fields == *inner,
            Type::Named(_) => resolve_object_fields(target, named_defs).is_some_and(|f| f == inner),
            _ => false,
        };
    }
    if crate::repr::is_named_nullable_union(scrut_ty) {
        let Type::Union(ms) = scrut_ty else { return false };
        let Some(Type::Named(n)) = ms.iter().find(|m| matches!(m, Type::Named(_))) else { return false };
        return match target {
            Type::Named(m) => m == n,
            Type::Object { fields, .. } => resolve_object_fields(&Type::Named(n.clone()), named_defs)
                .is_some_and(|f| *f == **fields),
            _ => false,
        };
    }
    false
}

/// Whether a record field of type `ty` holds nothing but a value of `ty`, whoever wrote it: the
/// record's layout gives it a slot of that kind. A literal, list or map field can hold what its
/// type does not say (#1290, #1310), and the walk gives an unshaped container its shape.
fn fixed_by_layout(ty: &Type) -> bool {
    match ty {
        Type::Int8 | Type::Int16 | Type::Int32 | Type::Int64 | Type::UInt8 | Type::UInt16 | Type::UInt32
        | Type::UInt64 | Type::Float32 | Type::Float64 | Type::Bool | Type::Str | Type::Null => true,
        Type::Union(members) => members.len() == 2 && members.contains(&Type::Null) && members.iter().all(fixed_by_layout),
        Type::Object { fields, sealed: true, .. } => fields.values().all(fixed_by_layout),
        _ => false,
    }
}

/// Whether every value of the sealed record `scrut_ty` passes `is target`, or, with `presence_only`,
/// `has target`. It holds only for a value held as that record.
pub(crate) fn record_test_is_known(scrut_ty: &Type, target: &Type, named_defs: &[(String, Type)], presence_only: bool) -> bool {
    let (Some(held), Some(wanted)) = (Type::sealed_fields(scrut_ty), resolve_object_fields(target, named_defs)) else {
        return false;
    };
    wanted.iter().all(|(key, want)| {
        held.get(key).is_some_and(|have| presence_only || have == want && fixed_by_layout(have))
    })
}

/// The fields of the record `ty` always is when non-null, if a value of `ty` is a bare record pointer:
/// a sealed record, `R | Null`, or the self-recursive `Named | Null`.
fn raw_record_fields(ty: &Type) -> Option<indexmap::IndexMap<String, Type>> {
    match ty {
        Type::Object { fields, sealed: true, .. } => Some(fields.clone().into()),
        _ if is_nullable_sealed_record(ty) || crate::repr::is_named_nullable_union(ty) => Type::nullable_record_fields(ty),
        _ => None,
    }
}

/// The record type of a raw record scrutinee, when `tp` is an object pattern that field reads can serve:
/// no `...rest` or type sub-pattern, every key a declared field (so its presence is static), and every
/// value constraint a literal that compares natively with the field's type.
pub(crate) fn nr_simple_object_pattern(tp: &TypedPattern, scrut_ty: &Type) -> Option<Type> {
    let tp = &*without_tests_by_type(tp, scrut_ty);
    let TypedPattern::Object { fields, rest: None, .. } = tp else { return None };
    let record = raw_record_fields(scrut_ty)?;
    let served = |f: &TypedPatternField| {
        f.type_test.is_none()
            && record.get(&f.key).is_some_and(|t| f.value_pattern.as_deref().is_none_or(|lit| native_eq_field(t, lit)))
    };
    if !fields.iter().all(served) {
        return None;
    }
    Some(Type::Object { fields: record.into(), sealed: true, name: None })
}

fn native_eq_field(field_ty: &Type, lit: &TypedExpr) -> bool {
    match (field_ty, lit) {
        (Type::Str | Type::StrLit(_), TypedExpr::StringLit(..)) => true,
        _ => native_eq_lit(field_ty, lit),
    }
}

/// The test of an object pattern `nr_simple_object_pattern` accepted: the pointer is non-null (when it
/// can be null) and each value-constrained field, read off the record, equals its literal.
pub(crate) fn lower_record_pattern_test(
    tp: &TypedPattern,
    scrut: Temp,
    scrut_ty: &Type,
    record_ty: &Type,
    builder: &mut FuncBuilder,
    ctx: &mut LowerCtx,
) -> Temp {
    let (TypedPattern::Object { fields, .. }, Type::Object { fields: record, .. }) = (tp, record_ty) else {
        unreachable!("accepted by nr_simple_object_pattern")
    };
    let nullable = !matches!(scrut_ty, Type::Object { .. });
    let tests: Vec<_> = fields.iter().filter_map(|f| Some((&f.key, f.value_pattern.as_deref()?, &record[&f.key]))).collect();
    let not_null = nullable.then(|| {
        let is_null = builder.alloc_temp(Type::Bool);
        builder.emit(Instruction::IsType { dst: is_null, val: scrut, ty: Type::Null });
        let dst = builder.alloc_temp(Type::Bool);
        builder.emit(Instruction::Unary { dst, op: UnaryOp::Not, operand: is_null, ty: Type::Bool });
        dst
    });
    if tests.is_empty() {
        return not_null.unwrap_or_else(|| builder.const_temp(Const::Bool(true)));
    }
    let null_edge = not_null.map(|cond| {
        let fields_block = builder.alloc_block("record_fields");
        let miss_block = builder.alloc_block("record_null");
        let merge_block = builder.alloc_block("record_test");
        builder.terminate(Terminator::CondJump { cond, then_block: fields_block, else_block: miss_block });
        builder.switch_to(miss_block);
        let miss = builder.const_temp(Const::Bool(false));
        builder.terminate(Terminator::Jump(merge_block));
        builder.switch_to(fields_block);
        (miss, miss_block, merge_block)
    });
    let record_temp = if nullable {
        // Same pointer: a borrowed alias of the scrutinee.
        let narrowed = builder.alloc_temp(record_ty.clone());
        builder.emit(Instruction::Bind { dst: narrowed, src: scrut, ty: record_ty.clone() });
        narrowed
    } else {
        scrut
    };
    let mut all: Option<Temp> = None;
    for (key, lit, field_ty) in tests {
        let got = lower_scrut_index(record_temp, record_ty, key, field_ty, builder, ctx);
        let lit_ty = lit.ty();
        let lit_raw = lower_expr(lit, builder, ctx);
        let operand_ty = if matches!(lit, TypedExpr::StringLit(..)) { Type::Str } else { field_ty.clone() };
        let lit_temp = if operand_ty == Type::Str { lit_raw } else { coerce_to_slot_type(lit_raw, &lit_ty, field_ty, builder) };
        let eq = builder.alloc_temp(Type::Bool);
        builder.emit(Instruction::Binary { dst: eq, op: BinOp::Eq, lhs: got, rhs: lit_temp, operand_ty, ty: Type::Bool });
        all = Some(match all {
            None => eq,
            Some(prev) => {
                let dst = builder.alloc_temp(Type::Bool);
                builder.emit(Instruction::Binary { dst, op: BinOp::And, lhs: prev, rhs: eq, operand_ty: Type::Bool, ty: Type::Bool });
                dst
            }
        });
    }
    let all = all.expect("tests is not empty");
    let Some((miss, miss_block, merge_block)) = null_edge else { return all };
    let hit_block = builder.current_block;
    builder.terminate(Terminator::Jump(merge_block));
    builder.switch_to(merge_block);
    let dst = builder.alloc_temp(Type::Bool);
    builder.emit(Instruction::Phi { dst, ty: Type::Bool, incomings: vec![(all, hit_block), (miss, miss_block)] });
    dst
}

/// Whether a match arm over a raw nullable sealed record scrutinee is served without boxing it.
fn nr_arm_is_raw(pattern: &TypedMatchPattern, scrut_ty: &Type) -> bool {
    match pattern {
        TypedMatchPattern::Is(tp @ TypedPattern::Object { .. }) | TypedMatchPattern::Has(tp @ TypedPattern::Object { .. }) => {
            nr_simple_object_pattern(tp, scrut_ty).is_some()
        }
        TypedMatchPattern::Else => true,
        TypedMatchPattern::Is(TypedPattern::Wildcard(_)) => true,
        TypedMatchPattern::Is(TypedPattern::Binding(_, ty, _)) => ty == scrut_ty,
        TypedMatchPattern::Is(TypedPattern::TypeCheck(Type::Null, _) | TypedPattern::TypeCheckDeep(Type::Null, _, _)) => true,
        TypedMatchPattern::Is(TypedPattern::TypeCheckDeep(target, named_defs, _)) => {
            nr_target_is_inner(scrut_ty, target, named_defs) || record_test_is_known(scrut_ty, target, named_defs, false)
        }
        TypedMatchPattern::Has(TypedPattern::TypeCheckDeep(target, named_defs, _)) => {
            record_test_is_known(scrut_ty, target, named_defs, true)
        }
        TypedMatchPattern::Has(TypedPattern::TypeCheck(target, _)) => record_test_is_known(scrut_ty, target, &[], true),
        _ => false,
    }
}

pub(crate) fn lower_match(
    scrutinee: &TypedExpr,
    arms: &[TypedMatchArm],
    result_type: &Type,
    builder: &mut FuncBuilder,
    ctx: &mut LowerCtx,
) -> Temp {
    // #163: a `*SumNode` local narrowed to a sub-union (an outer match's `else` arm) is matched as
    // the stored sum: the arms test the same node's tag, without converting it into the sub-union
    // (a projection or a materialized box of the whole subtree per nested match).
    let widened = crate::lower::expr::widen_narrowed_sum_local(scrutinee, builder);
    let scrutinee = widened.as_ref().unwrap_or(scrutinee);
    let compares_only = arms.iter().all(|arm| {
        match &arm.pattern {
            TypedMatchPattern::Else | TypedMatchPattern::Is(TypedPattern::Wildcard(_)) => true,
            TypedMatchPattern::Is(TypedPattern::Literal(lit)) => matches!(lit.as_ref(), TypedExpr::StringLit(..)),
            _ => false,
        }
    });
    let string_read = compares_only.then(|| crate::lower::expr::as_string_read(scrutinee)).flatten();
    let scrutinee = string_read.as_ref().unwrap_or(scrutinee);
    let scrut_ty = scrutinee.ty();
    let raw_scrut = lower_expr(scrutinee, builder, ctx);
    // PERFORMANCE.md § Nullable sums: a `S | Null` scrutinee is a raw nullable `*SumNode`. Variant arms test the inline
    // tag (null-guarded `SumTagEq`) and `is Null` is a pointer test, so it is NOT boxed when every
    // arm is one of those (or a catch-all). Otherwise it is boxed (a fresh +1 materialized map or
    // the null box) and the arms run the boxed tests.
    let ns_raw = is_nullable_sum(&scrut_ty) && arms.iter().all(|arm| ns_arm_is_raw(&arm.pattern, &scrut_ty));
    // `is`/`has` pattern tests use runtime tag dispatch (lin_get_tag), which needs a
    // boxed TaggedVal*. Box a concrete scrutinee so type checks see a real tag — unless every
    // arm is a scalar literal / catch-all over a scalar scrutinee, in which case dispatch is a
    // native integer compare and the box is pure overhead (see `scrutinee_needs_boxing`).
    // A raw nullable sealed record (`R | Null`) scrutinee whose every arm is a null test, an `is R`
    // (non-null) test or a catch-all stays unboxed: the arms are pointer tests (`IsType` on the
    // NullableRecord repr), so no per-match box and no schema walk (#187).
    let nr_raw = raw_record_fields(&scrut_ty).is_some() && arms.iter().all(|arm| nr_arm_is_raw(&arm.pattern, &scrut_ty));
    let scrut_temp = if ns_raw || nr_raw {
        raw_scrut
    } else if is_nullable_sum(&scrut_ty) {
        let json_ty = Type::TypeVar(u32::MAX);
        let boxed = builder.alloc_temp(json_ty.clone());
        builder.emit(Instruction::Coerce { dst: boxed, src: raw_scrut, from_ty: scrut_ty.clone(), to_ty: json_ty.clone() });
        boxed
    } else if scrutinee_needs_boxing(&scrut_ty, arms) {
        let boxed = box_to_json(raw_scrut, &scrut_ty, builder);
        // `box_to_json` allocates a FRESH transient 16-byte box unless `is_union_ty` holds for the
        // scrutinee (then it forwards the existing box). A resolved `T | Null` sealed record is NOT
        // `is_union_ty` (raw nullable pointer), so it is boxed here via `lin_box_record`, which
        // RETAINS the struct. Nothing else owns that box, so without
        // this it leaked once per match evaluation (#126; a sealed record leaked the same way).
        if boxed != raw_scrut {
            if is_sealed_scalar_repr(&scrut_ty)
                || is_nullable_sealed_record(&scrut_ty)
            {
                // The sealed->AnyVal box owns its own +1 of the struct (`lin_box_record` retains,
                // or a fresh materialised map): release shell AND inner at scope exit.
            } else {
                // Every other box borrows the payload (the raw value keeps its own +1), so only
                // the shell is reclaimed.
            }
        }
        boxed
    } else {
        raw_scrut
    };
    // The entry below is scoped to THIS match: the box is released with the scope that owns it, so a
    // later `is`/match on the same temp outside that scope must not find it (#491 review: an `is`
    // after a branch-local match walked the released box).
    let mut sum_box_key: Option<Temp> = None;
    // A raw (non-nullable) `SumNode` scrutinee whose `is R` arm cannot use the tag fast path falls
    // back to the schema walk, which needs a boxed value: materialise it ONCE for the whole match
    // (owned by the match scope), not once per arm.
    if scrut_temp == raw_scrut
        && !builder.sum_scrut_box.contains_key(&scrut_temp)
        && crate::repr::sum_type_eligible(&scrut_ty)
        && builder.temp_types.get(&scrut_temp).is_some_and(|t| *t == scrut_ty)
        && arms.iter().any(|arm| match &arm.pattern {
            TypedMatchPattern::Is(TypedPattern::TypeCheckDeep(target, named_defs, _)) => {
                sum_deep_test_needs_box(&scrut_ty, target, named_defs)
            }
            _ => false,
        })
    {
        let json_ty = Type::TypeVar(u32::MAX);
        let boxed = builder.alloc_temp(json_ty.clone());
        builder.emit(Instruction::Coerce { dst: boxed, src: scrut_temp, from_ty: scrut_ty.clone(), to_ty: json_ty.clone() });
        builder.sum_scrut_box.insert(scrut_temp, boxed);
        sum_box_key = Some(scrut_temp);
    }
    let merge_block = builder.alloc_block("match_merge");
    let result_dst = builder.alloc_temp(result_type.clone());
    // Collect (arm_result, predecessor_block) for a Phi in the merge block — a shared
    // Copy target would be overwritten per-arm by the single-pass codegen.
    let mut incomings: Vec<(Temp, BlockId)> = Vec::new();
    // Plain SSA `var` slots reassigned inside arms are reconciled at the merge with join phis
    // (same scheme as `lower_if`); otherwise a read after the match sees an arm-local temp.
    let pre_slots = builder.plain_var_slot_snapshot(ctx);
    let mut arm_branches: Vec<(Vec<(usize, Temp)>, Option<BlockId>)> = Vec::new();
    // PERFORMANCE.md § Nullable sums: when the result is `S | Null`, or a boxed union that some arm reaches from a
    // `*SumNode` / `S | Null` (a fresh materialized box), every arm goes through
    // `coerce_if_branch` (as `lower_if` does) so each yields an independent +1 the merge owns.
    // A plain sum result (`S`) likewise: an arm that builds a fresh node and an arm that
    // forwards a borrowed one (`is Add => { …swapped… }` / `else => e`) merged unowned and the
    // return then retained the merge, leaking every freshly built node.
    // Only when every arm is a same-layout sum value or a literal built straight into the sum:
    // an arm of a DIFFERENT union type (a generic `err(...)` returning a wider union) keeps the
    // projecting `coerce_to_slot_type` path.
    let sum_arms_direct = crate::repr::sum_type_eligible(result_type)
        && arms.iter().all(|a| {
            Type::same_sum_tags(&a.body.ty(), result_type)
                || matches!(&a.body, TypedExpr::MakeObject { spreads, .. } if spreads.is_empty())
                || narrowed_sum_slot_read(&a.body, result_type, builder, ctx)
        });
    let branch_owned = is_nullable_sum(result_type)
        || sum_arms_direct
        || (is_union_ty(result_type)
            && !crate::repr::sum_type_eligible(result_type)
            && arms.iter().any(|a| {
                let t = a.body.ty();
                is_nullable_sum(&t) || crate::repr::sum_type_eligible(&t)
            }));

    let mut covered_variants: std::collections::HashSet<String> = std::collections::HashSet::new();
    let mut last_arm_is_bare_tag = false;
    for (i, arm) in arms.iter().enumerate() {
        // An arm that can never match a raw sum (#493) is not lowered at all: its bindings would read
        // the node as an array/box. Control falls through to the next arm from the current block.
        if raw_sum_pattern_never_matches(&arm.pattern, scrut_temp, &scrut_ty, builder) {
            continue;
        }
        let is_last = i == arms.len() - 1;
        let body_block = builder.alloc_block(format!("arm_{}_body", i));
        // Tag the arm body block with its source span for coverage. next/nofall blocks
        // cover no distinct source region and stay None.
        builder.set_block_span(body_block, arm.body.span());
        let next_block = if is_last {
            // Last arm: no fallthrough needed (compiler ensures exhaustiveness).
            builder.alloc_block("arm_nofall")
        } else {
            builder.alloc_block(format!("arm_{}_next", i))
        };

        // Test the pattern. `scrut_ty` is threaded so a closed-concrete-union
        // scrutinee can take the cheap discriminator fast path for an `is V` arm.
        let matched = lower_match_pattern(&arm.pattern, scrut_temp, &scrut_ty, &arm.body, builder, ctx);
        // Which variants the unguarded arms name by a bare tag test (`is V` over a raw sum node). A match whose
        // unguarded bare-tag arms name every variant cannot fall off its last arm: every earlier arm failed,
        // and a `SumNode` of this sum type only ever carries one of its own tags (built from a variant
        // literal, or projected by a checked narrowing / `fromJson`). The fall-off is then left unreachable
        // instead of a panic, which lets LLVM drop the tag range check in front of the jump table. Anything
        // else (a `has` arm that tests fields, a guard, a union pattern) is not counted, so a match that is
        // only partially covered keeps its "non-exhaustive match" panic.
        if !ns_raw
            && !nr_raw
            && scrut_temp == raw_scrut
            && arm.guard.is_none()
            && crate::repr::sum_type_eligible(&scrut_ty)
            && builder.temp_types.get(&scrut_temp).is_some_and(|t| *t == scrut_ty)
        {
            if let PatternTest::Cond(c) = &matched {
                let tag_test = builder
                    .blocks
                    .iter()
                    .find(|b| b.id == builder.current_block)
                    .and_then(|b| b.instructions.last())
                    .and_then(|i| match i {
                        Instruction::SumTagEq { dst, val, disc_value, .. } if dst == c && *val == scrut_temp => Some(disc_value.clone()),
                        _ => None,
                    });
                if let Some(d) = tag_test {
                    covered_variants.insert(d);
                    if is_last {
                        last_arm_is_bare_tag = true;
                    }
                }
            }
        }

        match matched {
            PatternTest::Always => {
                // Unconditional match (else arm or wildcard).
                builder.terminate(Terminator::Jump(body_block));
            }
            PatternTest::Cond(cond_temp) => {
                builder.terminate(Terminator::CondJump {
                    cond: cond_temp,
                    then_block: body_block,
                    else_block: next_block,
                });
            }
        }

        // Emit body. Each arm gets its own ownership scope so heap temps it allocates
        // (bindings, body intermediates) are released within the arm — not at the
        // enclosing scope exit, where only one arm actually executed (releasing another
        // arm's temps there frees an undefined value / breaks SSA dominance).
        builder.switch_to(body_block);

        // Bind pattern variables BEFORE the guard — the guard may reference them
        // (e.g. `has { name, age } when age > 30`).
        lower_match_bindings(&arm.pattern, scrut_temp, builder, ctx);

        // If there's a guard, test it. On failure, discard this arm's scope (its bindings
        // are unused) and fall through to the next arm.
        if let Some(guard) = &arm.guard {
            let guard_val = lower_expr(guard, builder, ctx);
            let guard_then = builder.alloc_block(format!("arm_{}_guard_ok", i));
            let guard_fail = builder.alloc_block(format!("arm_{}_guard_fail", i));
            // The guard-ok block is reached only when the guard expression evaluated true,
            // so it is a distinct coverage region. guard_fail stays None.
            builder.set_block_span(guard_then, guard.span());
            builder.terminate(Terminator::CondJump {
                cond: guard_val,
                then_block: guard_then,
                else_block: guard_fail,
            });
            builder.switch_to(guard_fail);
            builder.terminate(Terminator::Jump(next_block));
            builder.switch_to(guard_then);
        }

        // UNBOXED SUM TYPE (unboxed-sumtype Stage 2): a sum-eligible object LITERAL arm body
        // flowing into a sum-typed match result is constructed DIRECTLY as a SumNode (with the
        // recursive-child pushdown), mirroring the `if`-branch path — skip the
        // build-boxed-then-project round-trip that mis-tags recursive children.
        let lit_target = sum_literal_target(result_type);
        let (arm_raw, arm_ty) = match lit_target.as_ref().and_then(|lt| try_lower_sum_literal(&arm.body, lt, builder, ctx)) {
            Some(t) => (t, lit_target.clone().unwrap()),
            None if sum_arms_direct && narrowed_sum_slot_read(&arm.body, result_type, builder, ctx) => {
                // #213: an arm returning the narrowed scrutinee (`is Num => e`) forwards the SUM
                // value itself. Lowering the narrowing Coerce (sum -> variant record) and
                // re-projecting it back built two fresh nodes nothing released. Forward the raw
                // node (borrowed): `coerce_if_branch` below takes the merge's own +1.
                super::rc::lower_sum_scrutinee_raw(&arm.body, builder, ctx)
                    .expect("narrowed_sum_slot_read checked")
            }
            None => (lower_expr(&arm.body, builder, ctx), arm.body.ty()),
        };
        if !builder.is_current_block_terminated() {
            let arm_val = if branch_owned {
                coerce_if_branch(arm_raw, &arm_ty, result_type, builder)
            } else {
                coerce_to_slot_type(arm_raw, &arm_ty, result_type, builder)
            };
            let arm_reassigned = builder.collect_reassigned_slots(&pre_slots, ctx);
            incomings.push((arm_val, builder.current_block));
            arm_branches.push((arm_reassigned, Some(builder.current_block)));
            builder.terminate(Terminator::Jump(merge_block));
        }
        builder.restore_plain_var_slots(&pre_slots, ctx);

        builder.switch_to(next_block);
    }

    // If we fall off the last arm without matching, emit a panic.
    let fall_off_unreachable = last_arm_is_bare_tag && {
        let canon = Type::sum_canon(&scrut_ty);
        match (Type::sum_type_discriminant(&canon), &canon) {
            (Some(key), Type::Union(variants)) => variants.iter().all(|v| match v {
                Type::Object { fields, .. } => matches!(fields.get(&key), Some(Type::StrLit(d)) if covered_variants.contains(d)),
                _ => false,
            }),
            _ => false,
        }
    };
    if !fall_off_unreachable {
        let panic_msg = builder.const_temp(Const::Str("non-exhaustive match".to_string()));
        builder.emit(Instruction::Panic { msg: panic_msg });
    }
    builder.terminate(Terminator::Unreachable);

    builder.switch_to(merge_block);
    if let Some(k) = sum_box_key {
        builder.sum_scrut_box.remove(&k);
    }
    merge_var_slots_n(builder, &pre_slots, &arm_branches);
    // Merge the arm results via a Phi (see lower_if). If no arm fell through to the merge
    // (all diverged), the phi has no incomings — still valid as the merge is unreachable.
    builder.emit(Instruction::Phi {
        dst: result_dst,
        ty: result_type.clone(),
        incomings,
    });
    result_dst
}

/// A match-arm body that is a bare read of a plain slot physically holding a `*SumNode` of the
/// match's own sum type, merely NARROWED by the checker to a variant (`is Num => e` / `else => e`
/// where `e: Ex`): the narrowing is an identity on the node, so the arm can forward the sum itself.
fn narrowed_sum_slot_read(body: &TypedExpr, result_type: &Type, builder: &FuncBuilder, ctx: &LowerCtx) -> bool {
    if !super::rc::is_sum_scrutinee_slot(body, builder, ctx) {
        return false;
    }
    let TypedExpr::LocalGet { slot, .. } = body else { return false };
    let Some(t) = builder.slots.get(slot) else { return false };
    builder.temp_types.get(t).is_some_and(|st| Type::same_sum_tags(st, result_type))
}

pub enum PatternTest {
    Always,
    Cond(Temp),
}

/// Whether a value of type `ty` can be a record: an object or map type, the dynamic `AnyVal` / a type
/// variable, a `Named` reference, or a union with such a member.
pub(crate) fn could_hold_record(ty: &Type) -> bool {
    match ty {
        Type::Object { .. } | Type::Map { .. } | Type::TypeVar(_) | Type::Named(_) => true,
        Type::Union(ms) => ms.iter().any(could_hold_record),
        _ => false,
    }
}

fn could_be_null(ty: &Type) -> bool {
    match ty {
        Type::Null | Type::TypeVar(_) => true,
        Type::Union(ms) => ms.iter().any(could_be_null),
        _ => false,
    }
}

/// #493: a raw sum scrutinee (`*SumNode`, or the nullable `S | Null` form) is always a record (or
/// null), so an array pattern, a literal of a non-record type, or a type check for a non-record type
/// can never match it. Those tests need a boxed `TaggedVal*` the raw node is not (an array pattern
/// fed it to `lin_map_get`, and `is Boolean` read the node as a tag and always matched): decide
/// them statically, as the `x is P` expression does (#491). `Null` still matches a nullable sum.
fn raw_sum_pattern_never_matches(pattern: &TypedMatchPattern, scrut: Temp, scrut_ty: &Type, builder: &FuncBuilder) -> bool {
    let raw_sum = |t: &Type| crate::repr::sum_type_eligible(t) || is_nullable_sum(t);
    if !raw_sum(scrut_ty) || !builder.temp_types.get(&scrut).is_some_and(|t| raw_sum(t)) {
        return false;
    }
    let nullable = is_nullable_sum(scrut_ty);
    let tp = match pattern {
        TypedMatchPattern::Is(tp) | TypedMatchPattern::Has(tp) => tp,
        TypedMatchPattern::Else => return false,
    };
    let never = |ty: &Type| !could_hold_record(ty) && !(nullable && could_be_null(ty));
    match tp {
        TypedPattern::Array { .. } => true,
        TypedPattern::Literal(e) => never(&e.ty()),
        TypedPattern::TypeCheck(ty, _) => never(ty),
        _ => false,
    }
}

pub(crate) fn lower_match_pattern(
    pattern: &TypedMatchPattern,
    scrut: Temp,
    scrut_ty: &Type,
    _body: &TypedExpr,
    builder: &mut FuncBuilder,
    ctx: &mut LowerCtx,
) -> PatternTest {
    if raw_sum_pattern_never_matches(pattern, scrut, scrut_ty, builder) {
        return PatternTest::Cond(builder.const_temp(Const::Bool(false)));
    }
    match pattern {
        TypedMatchPattern::Else => PatternTest::Always,
        // Raw record scrutinee (see `nr_raw`): the fields are read straight off the record.
        TypedMatchPattern::Is(tp @ TypedPattern::Object { .. }) | TypedMatchPattern::Has(tp @ TypedPattern::Object { .. })
            if builder.temp_types.get(&scrut).is_some_and(|t| t == scrut_ty && nr_simple_object_pattern(tp, t).is_some()) =>
        {
            let record_ty = nr_simple_object_pattern(tp, scrut_ty).expect("checked by the guard");
            PatternTest::Cond(lower_record_pattern_test(tp, scrut, scrut_ty, &record_ty, builder, ctx))
        }
        // A literal pattern matches by VALUE, not type: compare the scrutinee to the
        // literal (e.g. `"yes" => ...` must only match the string "yes", not every string).
        TypedMatchPattern::Is(TypedPattern::Literal(lit)) => {
            let lit_ty = lit.ty();
            let lit_raw = lower_expr(lit, builder, ctx);
            // The scrutinee's RUNTIME representation — not its static type — decides the compare.
            // `lower_match` leaves a scalar scrutinee unboxed when every arm is a scalar literal
            // (`scrutinee_needs_boxing`); everything else arrives as a boxed `TaggedVal*` whose
            // temp type is the AnyVal wildcard or a union.
            let scrut_repr_ty = builder
                .temp_types
                .get(&scrut)
                .cloned()
                .unwrap_or(Type::TypeVar(u32::MAX));
            if native_eq_lit(&scrut_repr_ty, lit) {
                // NATIVE compare: both operands are raw scalar registers. Coerce the literal to
                // the scrutinee's type first — `native_eq_lit` has proven that coercion exact for
                // this value. It is also load-bearing for correctness: codegen's own width
                // reconciliation zero-extends by the SOURCE type's signedness, which for a
                // 32-bit-typed `is -1` against an i64 scrutinee would give 0xFFFFFFFF.
                let lit_temp = coerce_to_slot_type(lit_raw, &lit_ty, &scrut_repr_ty, builder);
                let dst = builder.alloc_temp(Type::Bool);
                builder.emit(Instruction::Binary {
                    dst,
                    op: BinOp::Eq,
                    lhs: scrut,
                    rhs: lit_temp,
                    operand_ty: scrut_repr_ty,
                    ty: Type::Bool,
                });
                return PatternTest::Cond(dst);
            }
            // Box the literal to AnyVal so both operands are TaggedVal* for lin_tagged_eq
            // (the scrutinee is already boxed).
            let lit_temp = box_to_json(lit_raw, &lit_ty, builder);
            let dst = builder.alloc_temp(Type::Bool);
            builder.emit(Instruction::Binary {
                dst,
                op: BinOp::Eq,
                lhs: scrut,
                rhs: lit_temp,
                operand_ty: Type::TypeVar(u32::MAX),
                ty: Type::Bool,
            });
            // The literal's box was only read by the comparison: reclaim it (one shell leaked per
            // `match x is "lit"` over a boxed scrutinee; found by the exact ownership verifier).
            PatternTest::Cond(dst)
        }
        // Array pattern (`is []`, `is [a, b]`, `is [x, ...rest]`): the value must be an
        // array of the right length (exact, or >= when a rest binding is present).
        TypedMatchPattern::Is(TypedPattern::Array { elements, rest, .. }) => {
            lower_array_pattern_test(elements, rest.is_some(), scrut, builder, ctx)
        }
        // Object pattern (`is { "type": "error", "message": _ }`): the value must be an
        // object that HAS the listed fields, with any value-constrained fields matching.
        // This mirrors the `has { .. }` object handling below. The generic `Is(tp)` arm's
        // bare `IsType` is wrong here — `pattern_type_check` maps an object pattern to
        // `Type::Never`, whose tag constant is 0xFF, so the tag check would never match.
        TypedMatchPattern::Is(tp @ TypedPattern::Object { .. }) => {
            lower_object_pattern_test(tp, scrut, scrut_ty, true, builder, ctx)
        }
        // `is <name>` (a binding) and `is _` (wildcard) match ANY value unconditionally —
        // they are named/anonymous catch-alls, not type checks. The generic arm below would
        // call pattern_type_check, which returns the binding's declared type (= the
        // scrutinee's static type, often AnyVal) and emit an `IsType` tag check that can fail
        // for a concrete value inside an AnyVal scrutinee (e.g. `match req["path"] is p when …`
        // never matched). Bindings always match; the value is bound in lower_match_bindings.
        TypedMatchPattern::Is(TypedPattern::Binding(..))
        | TypedMatchPattern::Is(TypedPattern::Wildcard(..)) => PatternTest::Always,
        // PERFORMANCE.md § Nullable sums: `is Null` on a raw `S | Null` scrutinee is a pointer-null test.
        TypedMatchPattern::Is(TypedPattern::TypeCheck(Type::Null, _) | TypedPattern::TypeCheckDeep(Type::Null, _, _))
            if is_nullable_sum(scrut_ty) && builder.temp_types.get(&scrut).is_some_and(is_nullable_sum) =>
        {
            let null_t = builder.const_temp(Const::Null);
            let dst = builder.alloc_temp(Type::Bool);
            builder.emit(Instruction::Binary {
                dst, op: BinOp::Eq, lhs: scrut, rhs: null_t, operand_ty: scrut_ty.clone(), ty: Type::Bool,
            });
            PatternTest::Cond(dst)
        }
        // Raw nullable sealed record scrutinee (see `nr_raw` in `lower_match`): `is Null` / `is R`
        // are pointer-null tests, decided by `IsType` on the NullableRecord repr.
        TypedMatchPattern::Is(TypedPattern::TypeCheck(Type::Null, _) | TypedPattern::TypeCheckDeep(Type::Null, _, _))
            if builder.temp_types.get(&scrut).is_some_and(|t| t == scrut_ty && (is_nullable_sealed_record(t) || crate::repr::is_named_nullable_union(t))) =>
        {
            let dst = builder.alloc_temp(Type::Bool);
            builder.emit(Instruction::IsType { dst, val: scrut, ty: Type::Null });
            PatternTest::Cond(dst)
        }
        TypedMatchPattern::Is(TypedPattern::TypeCheckDeep(target, named_defs, _))
            if (is_nullable_sealed_record(scrut_ty) || crate::repr::is_named_nullable_union(scrut_ty))
                && builder.temp_types.get(&scrut).is_some_and(|held| !is_union_ty(held))
                && nr_target_is_inner(scrut_ty, target, named_defs) =>
        {
            let dst = builder.alloc_temp(Type::Bool);
            builder.emit(Instruction::IsType { dst, val: scrut, ty: target.clone() });
            PatternTest::Cond(dst)
        }
        // `is S` on a raw `S | Null` sum: every non-null value is an `S`.
        TypedMatchPattern::Is(TypedPattern::TypeCheck(target, _) | TypedPattern::TypeCheckDeep(target, _, _))
            if is_whole_nullable_sum(scrut_ty, target) && builder.temp_types.get(&scrut).is_some_and(is_nullable_sum) =>
        {
            let dst = builder.alloc_temp(Type::Bool);
            builder.emit(Instruction::IsType { dst, val: scrut, ty: target.clone() });
            PatternTest::Cond(dst)
        }
        TypedMatchPattern::Is(TypedPattern::TypeCheckDeep(target, named_defs, _))
            if builder.temp_types.get(&scrut) == Some(scrut_ty) && record_test_is_known(scrut_ty, target, named_defs, false) =>
        {
            PatternTest::Always
        }
        TypedMatchPattern::Has(TypedPattern::TypeCheckDeep(target, named_defs, _))
            if builder.temp_types.get(&scrut) == Some(scrut_ty) && record_test_is_known(scrut_ty, target, named_defs, true) =>
        {
            PatternTest::Always
        }
        TypedMatchPattern::Has(TypedPattern::TypeCheck(target, _))
            if builder.temp_types.get(&scrut) == Some(scrut_ty) && record_test_is_known(scrut_ty, target, &[], true) =>
        {
            PatternTest::Always
        }
        // `is <Named>` where the name resolves to a non-empty object shape (a user object-type
        // alias like `Person`): a bare tag check (or the mere field-presence the earlier rule
        // folded into ADR-029 checked) matches
        // objects with the WRONG field types, which is unsound once the arm narrows the binding.
        // Deep-validate field types recursively via the `fromJson` structural walker (ADR-029).
        // `scrut` is the already-boxed scrutinee; `MatchesSchema` borrows it (no ownership change).
        TypedMatchPattern::Is(TypedPattern::TypeCheckDeep(target, named_defs, _)) => {
            if list_test_decided_by_tag(scrut_ty, target) {
                if is_definitely_subtype(scrut_ty, target) {
                    return PatternTest::Always;
                }
                let dst = builder.alloc_temp(Type::Bool);
                builder.emit(Instruction::IsType { dst, val: scrut, ty: target.clone() });
                return PatternTest::Cond(dst);
            }
            // FAST PATH: when the scrutinee's static type is a closed concrete union
            // the value is type-guaranteed to conform to exactly one variant, so a
            // cheap discriminator (StrLit field value / field presence) suffices to
            // SELECT V — the recursive `MatchesSchema` re-validation is redundant.
            // Falls back to `MatchesSchema` whenever the fast path isn't proven sound.
            if matches!(target, Type::Map { .. }) && is_definitely_subtype(scrut_ty, target) {
                // CK.2 for a map target: the static type already is that map type.
                return PatternTest::Always;
            }
            if let Some(disc) = union_discriminator(scrut_ty, target, named_defs) {
                let cond = emit_discriminator(&disc, scrut, scrut_ty, builder);
                return PatternTest::Cond(cond);
            }
            // A raw `SumNode` scrutinee is not a `TaggedVal*`: `lower_match` materialised one boxed
            // copy for the whole match (`sum_scrut_box`), walked here.
            let sum = builder.temp_types.get(&scrut).is_some_and(|t| crate::repr::sum_type_eligible(t) || is_nullable_sum(t));
            let val = builder.sum_scrut_box.get(&scrut).copied().unwrap_or(scrut);
            let deferred = builder.compound_pattern > 0;
            builder.deferred_narrowing |= deferred;
            let walk = |builder: &mut FuncBuilder| {
                let dst = builder.alloc_temp(Type::Bool);
                let val = boxed_for_walk(val, builder);
                builder.emit(Instruction::MatchesSchema { dst, val, target: target.clone(), named_defs: named_defs.clone(), deferred });
                dst
            };
            PatternTest::Cond(match super::member_test::member_test(scrut_ty, target, named_defs).filter(|_| !sum) {
                Some(test) => super::member_test::emit_member_test(&test, scrut, scrut_ty, builder, ctx, walk),
                None => walk(builder),
            })
        }
        TypedMatchPattern::Is(tp) => {
            let (check_ty, _) = pattern_type_check(tp);
            // CK.2: when the scrutinee's static type already proves the `is T` test
            // always succeeds, skip the IsType instruction entirely. Same soundness
            // rule as the `TypedExpr::Is` site: both sides must be fully concrete.
            if is_definitely_subtype(scrut_ty, &check_ty) {
                return PatternTest::Always;
            }
            if let Some(test) = lower_literal_type_test(&check_ty, scrut, scrut_ty, builder, ctx) {
                return test;
            }
            let dst = builder.alloc_temp(Type::Bool);
            // A list or map test that only became one by specialising a generic `is T`.
            if names_a_checked_map(&check_ty) || (names_a_list(&check_ty) && !list_test_decided_by_tag(scrut_ty, &check_ty)) {
                let deferred = builder.compound_pattern > 0;
                let val = boxed_for_walk(scrut, builder);
                builder.emit(Instruction::MatchesSchema { dst, val, target: check_ty, named_defs: vec![], deferred });
                builder.deferred_narrowing |= deferred;
                return PatternTest::Cond(dst);
            }
            builder.emit(Instruction::IsType {
                dst,
                val: scrut,
                ty: check_ty,
            });
            PatternTest::Cond(dst)
        }
        // `has [a, ...rest]`: array shape check — value is an array with at least the
        // listed elements (rest ⇒ at-least, else exact).
        TypedMatchPattern::Has(TypedPattern::Array { elements, rest, .. }) => {
            lower_array_pattern_test(elements, rest.is_some(), scrut, builder, ctx)
        }
        // `has` of a literal is value equality, as `is`.
        TypedMatchPattern::Has(tp @ TypedPattern::Literal(_)) => {
            lower_match_pattern(&TypedMatchPattern::Is(tp.clone()), scrut, scrut_ty, _body, builder, ctx)
        }
        TypedMatchPattern::Has(TypedPattern::TypeCheck(ty, span)) => {
            lower_has_type(ty, None, *span, scrut, scrut_ty, builder, ctx)
        }
        TypedMatchPattern::Has(TypedPattern::TypeCheckDeep(ty, named_defs, span)) => {
            lower_has_type(ty, Some(named_defs), *span, scrut, scrut_ty, builder, ctx)
        }
        TypedMatchPattern::Has(tp) => lower_object_pattern_test(tp, scrut, scrut_ty, false, builder, ctx),
    }
}

/// `has T`: for an object type, the value is an object with each of `T`'s fields present, their types
/// unchecked (spec §11.2); for a union, `has` of any member; for any other type, the `is T` test.
fn lower_has_type(
    ty: &Type,
    // `Some` when the checker asked for a deep test of `ty`.
    named_defs: Option<&[(String, Type)]>,
    span: lin_common::Span,
    scrut: Temp,
    scrut_ty: &Type,
    builder: &mut FuncBuilder,
    ctx: &mut LowerCtx,
) -> PatternTest {
    // The member tests read a box; a raw sum node is materialised once for all of them.
    let held = builder.temp_types.get(&scrut).cloned();
    if let Some(held) = held.filter(|t| crate::repr::sum_type_eligible(t) || is_nullable_sum(t)) {
        let json_ty = Type::TypeVar(u32::MAX);
        let boxed = builder.alloc_temp(json_ty.clone());
        builder.emit(Instruction::Coerce { dst: boxed, src: scrut, from_ty: held, to_ty: json_ty.clone() });
        return lower_has_type(ty, named_defs, span, boxed, &json_ty, builder, ctx);
    }
    let resolved = match ty {
        Type::Named(n) => named_defs.unwrap_or_default().iter().find(|(k, _)| k == n).map_or(ty, |(_, body)| body),
        _ => ty,
    };
    match resolved {
        Type::Union(members) => {
            let mut any: Option<Temp> = None;
            for member in members {
                let test = match lower_has_type(member, named_defs, span, scrut, scrut_ty, builder, ctx) {
                    PatternTest::Cond(c) => c,
                    PatternTest::Always => return PatternTest::Always,
                };
                any = Some(match any {
                    None => test,
                    Some(prev) => {
                        let dst = builder.alloc_temp(Type::Bool);
                        builder.emit(Instruction::Binary {
                            dst, op: BinOp::Or, lhs: prev, rhs: test, operand_ty: Type::Bool, ty: Type::Bool,
                        });
                        dst
                    }
                });
            }
            PatternTest::Cond(any.unwrap_or_else(|| builder.const_temp(Const::Bool(false))))
        }
        Type::Object { fields, .. } => {
            let present = TypedPattern::Object {
                fields: fields
                    .iter()
                    .map(|(key, ty)| TypedPatternField {
                        key: key.clone(),
                        binding_slot: None,
                        value_pattern: None,
                        type_test: None,
                        ty: ty.clone(),
                        key_declared: false,
                    })
                    .collect(),
                rest: None,
                span,
            };
            lower_object_pattern_test(&present, scrut, scrut_ty, false, builder, ctx)
        }
        _ => {
            let member = resolved.clone();
            let test = match named_defs {
                Some(defs) if names_a_list(&member) || matches!(member, Type::Map { .. }) => {
                    TypedPattern::TypeCheckDeep(member, defs.to_vec(), span)
                }
                _ => TypedPattern::TypeCheck(member, span),
            };
            let body = TypedExpr::NullLit(span);
            lower_match_pattern(&TypedMatchPattern::Is(test), scrut, scrut_ty, &body, builder, ctx)
        }
    }
}

fn union_members(ty: &Type) -> &[Type] {
    match ty {
        Type::Union(members) => members,
        other => std::slice::from_ref(other),
    }
}

/// An `is` target that is an array or tuple type (or a union holding one) with elements to check.
pub(crate) fn names_a_list(ty: &Type) -> bool {
    union_members(ty).iter().any(|m| match m {
        Type::Array(elem) => !matches!(**elem, Type::TypeVar(_)),
        Type::FixedArray(_) => true,
        _ => false,
    })
}

/// An `is` target that is a map (or a union holding one) with a value type to check.
pub(crate) fn names_a_checked_map(ty: &Type) -> bool {
    union_members(ty).iter().any(|m| matches!(m, Type::Map { value, .. } if !matches!(**value, Type::TypeVar(_))))
}

/// Whether `is <target>` over a list type needs no look at the elements: every list the scrutinee's
/// static type allows is already one of the target's lists.
pub(crate) fn list_test_decided_by_tag(scrut_ty: &Type, target: &Type) -> bool {
    let is_list = |t: &Type| matches!(t, Type::Array(_) | Type::FixedArray(_));
    let targets = union_members(target);
    targets.iter().any(is_list)
        && !targets.iter().any(|t| matches!(t, Type::Object { .. } | Type::Map { .. } | Type::Named(_)))
        && union_members(scrut_ty).iter().all(|m| match m {
            Type::TypeVar(_) | Type::Named(_) => false,
            m if is_list(m) => targets.iter().any(|t| is_list(t) && is_definitely_subtype(m, t)),
            _ => true,
        })
}

/// ADR-010: `is L` where `L` is (or is a union containing) a string/integer LITERAL type tests by
/// VALUE — a literal type has no runtime tag of its own (`"r"` is a `String`, `3` an `Int32`), so
/// the bare `IsType` tag check would accept every string / integer. Each literal member becomes a
/// literal-pattern equality test and every other member a plain `is T` test; the results are
/// OR-ed (each sub-test is a pure compare, so no short-circuit is needed). `None` when `ty` has no
/// literal member (the caller keeps the plain tag check).
pub(crate) fn lower_literal_type_test(
    ty: &Type,
    scrut: Temp,
    scrut_ty: &Type,
    builder: &mut FuncBuilder,
    ctx: &mut LowerCtx,
) -> Option<PatternTest> {
    let members: Vec<Type> = match ty {
        Type::Union(ms) => ms.clone(),
        other => vec![other.clone()],
    };
    if !members.iter().any(|m| matches!(m, Type::StrLit(_) | Type::IntLit(_))) {
        return None;
    }
    let span = lin_common::Span::dummy();
    let null_body = TypedExpr::NullLit(span);
    let mut acc: Option<Temp> = None;
    for m in members {
        // A record/map member would need a field-type check, not this tag check (`{ "k": "s" }`
        // is not a `{ "k": Int32 }`). It never gets here: the checker types a union with such a
        // member as `TypeCheckDeep` (`check_pattern`'s `needs_deep`), which lowers to a
        // whole-union `MatchesSchema` whose descriptor checks string literals by value.
        debug_assert!(
            !matches!(&m, Type::Object { fields, .. } if !fields.is_empty()) && !matches!(&m, Type::Map { .. }),
            "lower_literal_type_test: structural member {m} must go through TypeCheckDeep"
        );
        let pat = match m {
            Type::StrLit(s) => TypedPattern::Literal(Box::new(TypedExpr::StringLit(s, Type::Str, span))),
            Type::IntLit(v) => {
                let storage = Type::IntLit(v).int_lit_storage().unwrap_or(Type::Int32);
                TypedPattern::Literal(Box::new(TypedExpr::IntLit(v, storage, span)))
            }
            other => TypedPattern::TypeCheck(other, span),
        };
        let cond = match lower_match_pattern(&TypedMatchPattern::Is(pat), scrut, scrut_ty, &null_body, builder, ctx) {
            PatternTest::Always => return Some(PatternTest::Always),
            PatternTest::Cond(c) => c,
        };
        acc = Some(match acc {
            None => cond,
            Some(prev) => {
                let dst = builder.alloc_temp(Type::Bool);
                builder.emit(Instruction::Binary {
                    dst,
                    op: BinOp::Or,
                    lhs: prev,
                    rhs: cond,
                    operand_ty: Type::Bool,
                    ty: Type::Bool,
                });
                dst
            }
        });
    }
    acc.map(PatternTest::Cond)
}

/// Lower an array pattern test (`is`/`has [p0, p1, ...rest]`): the value must be an array of the
/// right length (exact, or `>=` when a rest binding is present) AND every non-binding element
/// sub-pattern (nested array/object, literal, type test) must match its element. Element
/// sub-tests only run once the length check has passed (branch + Phi) so an out-of-range index is
/// never evaluated.
pub(crate) fn lower_array_pattern_test(
    elements: &[TypedPattern],
    at_least: bool,
    scrut: Temp,
    builder: &mut FuncBuilder,
    ctx: &mut LowerCtx,
) -> PatternTest {
    builder.compound_pattern += 1;
    let test = array_pattern_parts(elements, at_least, scrut, builder, ctx);
    settle_compound(test, builder)
}

/// Close one level of a compound pattern; the outermost applies or drops what its parts recorded.
fn settle_compound(test: PatternTest, builder: &mut FuncBuilder) -> PatternTest {
    builder.compound_pattern -= 1;
    if builder.compound_pattern == 0 && std::mem::take(&mut builder.deferred_narrowing) {
        let matched = match test {
            PatternTest::Cond(c) => c,
            PatternTest::Always => builder.const_temp(Const::Bool(true)),
        };
        let dst = builder.alloc_temp(Type::Null);
        builder.emit(Instruction::Call {
            dst,
            callee: CallTarget::Named("lin_narrow_settle".to_string()),
            args: vec![matched],
            ret_ty: Type::Null,
        });
        return PatternTest::Cond(matched);
    }
    test
}

fn array_pattern_parts(
    elements: &[TypedPattern],
    at_least: bool,
    scrut: Temp,
    builder: &mut FuncBuilder,
    ctx: &mut LowerCtx,
) -> PatternTest {
    let len_ok = builder.alloc_temp(Type::Bool);
    builder.emit(Instruction::ArrayLenCheck {
        dst: len_ok,
        val: scrut,
        n: elements.len() as u64,
        at_least,
    });
    let subs: Vec<(usize, &TypedPattern)> = elements
        .iter()
        .enumerate()
        .filter(|(_, p)| !matches!(p, TypedPattern::Binding(..) | TypedPattern::Wildcard(..)))
        .collect();
    if subs.is_empty() {
        return PatternTest::Cond(len_ok);
    }
    let json_ty = Type::TypeVar(u32::MAX);
    let scrut_ty = builder.temp_types.get(&scrut).cloned().unwrap_or(json_ty.clone());
    let fail_block = builder.alloc_block("arr_pat_fail");
    let join_block = builder.alloc_block("arr_pat_join");
    let mut cond = len_ok;
    for (i, sub) in subs {
        let next = builder.alloc_block("arr_pat_sub");
        builder.terminate(Terminator::CondJump { cond, then_block: next, else_block: fail_block });
        builder.switch_to(next);
        let idx = builder.const_temp(Const::Int(i as i64, Type::Int64));
        let elem = builder.alloc_temp(json_ty.clone());
        builder.emit(Instruction::Index {
            dst: elem, object: scrut, key: idx,
            obj_ty: scrut_ty.clone(), key_ty: Type::Int64, result_ty: json_ty.clone(),
            nonneg: false,
            proven_inbounds: false,
        });
        // The boxed element fetch is a fresh +1; release it with this sub-test's scope.
        let test = match lower_match_pattern(
            &TypedMatchPattern::Is(sub.clone()), elem, &json_ty, &TypedExpr::NullLit(lin_common::Span::dummy()), builder, ctx,
        ) {
            PatternTest::Cond(c) => c,
            PatternTest::Always => builder.const_temp(Const::Bool(true)),
        };
        cond = test;
    }
    let done = builder.current_block;
    builder.terminate(Terminator::Jump(join_block));
    builder.switch_to(fail_block);
    let f = builder.const_temp(Const::Bool(false));
    let fail_from = builder.current_block;
    builder.terminate(Terminator::Jump(join_block));
    builder.switch_to(join_block);
    let dst = builder.alloc_temp(Type::Bool);
    builder.emit(Instruction::Phi {
        dst,
        ty: Type::Bool,
        incomings: vec![(cond, done), (f, fail_from)],
    });
    PatternTest::Cond(dst)
}

/// Lower an object pattern test (`is`/`has { k: v, .. }`): the scrutinee must be an object
/// that HAS the listed fields, with each value-constrained field equal to its literal. Used
/// by both `Is(Object)` and `Has(Object)` — for an object shape check the two are equivalent
/// (tag-is-object + required fields + value constraints).
/// Whether the static type of the scrutinee decides an object pattern without looking at the
/// value's fields. `static_ty` must be a union in which
///   - every object member declares each required field with a type that does not admit `Null`
///     (so the key is present), and each string discriminant as exactly that literal type;
///   - every other member is never an object at runtime (a scalar, `Null`, a string, an array).
/// A value of the union that is an object is then one of those members, by typing, and matches.
/// The record types stay open and structural: nothing here depends on sealing.
fn object_pattern_decided_by_type(
    static_ty: &Type,
    tp: &TypedPattern,
    required_fields: &[String],
    str_fields: &[(String, String)],
) -> bool {
    let (Type::Union(members), TypedPattern::Object { fields: pat_fields, .. }) = (static_ty, tp) else { return false };
    let only_presence_and_string_tests = pat_fields.iter().all(|f| {
        f.type_test.is_none() && matches!(f.value_pattern.as_deref(), None | Some(TypedExpr::StringLit(..)))
    });
    if !only_presence_and_string_tests {
        return false;
    }
    let never_an_object = |m: &Type| {
        m.is_numeric() || matches!(m, Type::Bool | Type::Null | Type::Str | Type::StrLit(_) | Type::IntLit(_) | Type::Array(_))
    };
    let satisfies = |m: &Type| match m {
        Type::Object { fields, .. } => {
            required_fields.iter().all(|k| fields.get(k.as_str()).is_some_and(|t| !ty_admits_null(t) && !t.is_any_val() && !matches!(t, Type::TypeVar(_))))
                && str_fields.iter().all(|(k, lit)| matches!(fields.get(k.as_str()), Some(Type::StrLit(l)) if l == lit))
        }
        _ => false,
    };
    members.iter().any(|m| matches!(m, Type::Object { .. })) && members.iter().all(|m| never_an_object(m) || satisfies(m))
}

/// Whether every object a value of `ty` can be, and that has the pattern's string literals, holds a
/// String at `key`.
fn string_field_by_type(ty: &Type, key: &str, fields: &[TypedPatternField]) -> bool {
    match ty {
        Type::Union(members) => members.iter().all(|m| string_field_by_type(m, key, fields)),
        Type::Object { fields: declared, .. } => {
            // A named record holds exactly its declared fields, so one lacking a literal's key
            // never matches.
            let exact = matches!(ty, Type::Object { sealed: true, name: Some(_), .. });
            let ruled_out = fields.iter().any(|f| match (f.value_pattern.as_deref(), declared.get(&f.key)) {
                (Some(TypedExpr::StringLit(want, _, _)), Some(Type::StrLit(has))) => want != has,
                (Some(TypedExpr::StringLit(..)), None) => exact,
                _ => false,
            });
            ruled_out || matches!(declared.get(key), Some(Type::Str | Type::StrLit(_)))
        }
        // A map of Strings holds one wherever it has the key, and a map that can hold none never
        // matches a literal.
        Type::Map { value, .. } => {
            matches!(**value, Type::Str | Type::StrLit(_))
                || never_a_string(value) && fields.iter().any(|f| matches!(f.value_pattern.as_deref(), Some(TypedExpr::StringLit(..))))
        }
        // The only object a stream can be is the runtime's own `Error`.
        Type::Stream(_) => true,
        ty => never_an_object_type(ty),
    }
}

fn never_an_object_type(ty: &Type) -> bool {
    ty.is_numeric()
        || matches!(
            ty,
            Type::Bool
                | Type::Null
                | Type::Str
                | Type::StrLit(_)
                | Type::IntLit(_)
                | Type::Array(_)
                | Type::FixedArray(_)
                | Type::Function { .. }
                | Type::Iterator(_)
                | Type::Shared(_)
                | Type::Promise(_)
                | Type::Opaque(..)
        )
}

fn never_a_string(ty: &Type) -> bool {
    match ty {
        Type::Union(members) => members.iter().all(never_a_string),
        Type::Str | Type::StrLit(_) => false,
        ty => never_an_object_type(ty) || matches!(ty, Type::Object { .. } | Type::Map { .. }),
    }
}

fn tests_for_string(f: &TypedPatternField) -> bool {
    f.binding_slot.is_none() && matches!(f.type_test.as_deref(), Some(TypedPattern::TypeCheck(Type::Str, _)))
}

/// `tp` without the String tests of its fields that `static_ty` already answers.
pub(crate) fn without_tests_by_type<'a>(tp: &'a TypedPattern, static_ty: &Type) -> Cow<'a, TypedPattern> {
    let TypedPattern::Object { fields, rest, span } = tp else { return Cow::Borrowed(tp) };
    let answered = |f: &TypedPatternField| {
        matches!(f.type_test.as_deref(), Some(TypedPattern::TypeCheck(Type::Str, _)))
            && string_field_by_type(static_ty, &f.key, fields)
    };
    if !fields.iter().any(answered) {
        return Cow::Borrowed(tp);
    }
    let fields = fields
        .iter()
        .map(|f| {
            let mut f = f.clone();
            if answered(&f) {
                f.type_test = None;
            }
            f
        })
        .collect();
    Cow::Owned(TypedPattern::Object { fields, rest: rest.clone(), span: *span })
}

pub(crate) fn lower_object_pattern_test(
    tp: &TypedPattern,
    scrut: Temp,
    static_ty: &Type,
    is_form: bool,
    builder: &mut FuncBuilder,
    ctx: &mut LowerCtx,
) -> PatternTest {
    let tp = &*without_tests_by_type(tp, static_ty);
    builder.compound_pattern += 1;
    let test = object_pattern_parts(tp, scrut, static_ty, is_form, builder, ctx);
    settle_compound(test, builder)
}

/// The discriminant value an object pattern over the sum `sum_ty` requires, when the tag alone
/// decides it: the only value constraint is on the discriminant, and that variant declares every
/// listed key with a type that cannot be null. A node carries exactly its variant's fields, so no
/// wider value has to be allowed for.
fn object_pattern_variant(tp: &TypedPattern, sum_ty: &Type) -> Option<String> {
    let TypedPattern::Object { fields, rest: None, .. } = tp else { return None };
    let disc_key = Type::sum_type_discriminant(sum_ty)?;
    let mut disc_value = None;
    for f in fields {
        match f.value_pattern.as_deref() {
            None if f.type_test.is_none() => {}
            Some(TypedExpr::StringLit(lit, _, _)) if f.key == disc_key && f.type_test.is_none() => {
                disc_value = Some(lit);
            }
            _ => return None,
        }
    }
    let disc_value = disc_value?;
    let Type::Union(variants) = sum_ty else { return None };
    let declared = variants.iter().find_map(|v| match v {
        Type::Object { fields, .. } if matches!(fields.get(&disc_key), Some(Type::StrLit(s)) if s == disc_value) => Some(fields),
        _ => None,
    })?;
    let present = |k: &String| {
        declared.get(k.as_str()).is_some_and(|t| !ty_admits_null(t) && !t.is_any_val() && !matches!(t, Type::TypeVar(_)))
    };
    pattern_required_fields(tp).iter().all(present).then(|| disc_value.clone())
}

fn object_pattern_parts(
    tp: &TypedPattern,
    scrut: Temp,
    static_ty: &Type,
    is_form: bool,
    builder: &mut FuncBuilder,
    ctx: &mut LowerCtx,
) -> PatternTest {
    // Heap-field SumNode Stage 3: `HasPattern` (→ `lin_value_has_field`) checks the tag byte at
    // offset 0 of the pointer, expecting a TaggedVal. A raw `*SumNode` has its RC field at offset 0
    // (not a tag byte), so `lin_value_has_field` misidentifies it and returns false for every field.
    // When the scrutinee is a SumNode-eligible union, coerce it to AnyVal (materialize to a boxed
    // `LinMap`, TAG_MAP) first, so `HasPattern` and the discriminant `Index` value-constraints see a
    // valid tagged object. The materialized pointer is registered as owned and released at scope end.
    let json_ty = Type::TypeVar(u32::MAX);
    if let Some(held) = builder.temp_types.get(&scrut) {
        let sum_ty = if crate::repr::sum_type_eligible(held) { Some(held.clone()) } else { crate::repr::nullable_sum(held) };
        if let Some(sum_ty) = sum_ty {
            if let Some(disc_value) = object_pattern_variant(tp, &sum_ty) {
                let dst = builder.alloc_temp(Type::Bool);
                builder.emit(Instruction::SumTagEq { dst, val: scrut, sum_ty, disc_value });
                return PatternTest::Cond(dst);
            }
        }
    }
    let actual_scrut = {
        let scrut_ty = builder.temp_types.get(&scrut).cloned().unwrap_or(json_ty.clone());
        // PERFORMANCE.md § Nullable sums: a raw `S | Null` node too (a null node materialises to the null box, which no
        // object pattern matches).
        if crate::repr::sum_type_eligible(&scrut_ty) || is_nullable_sum(&scrut_ty) {
            let materialized = builder.alloc_temp(json_ty.clone());
            builder.emit(Instruction::Coerce {
                dst: materialized, src: scrut, from_ty: scrut_ty, to_ty: json_ty.clone(),
            });
            materialized
        } else {
            scrut
        }
    };
    let mut required_fields = pattern_required_fields(tp);
    if is_form {
        // `is { "k": "b", "x": x }`: a plain variable sub-pattern on a NULLABLE field is
        // irrefutable (an absent key reads as `null`, which the field type admits), so it does not
        // require the key to be present. Must agree with `object_arm_covers` in lin-check's
        // exhaustiveness pass, which counts such an arm as covering its variant (#235).
        if let TypedPattern::Object { fields, .. } = tp {
            for f in fields {
                if f.value_pattern.is_none() && f.type_test.is_none() && f.key_declared
                    && ty_admits_null(&f.ty)
                {
                    required_fields.retain(|k| *k != f.key);
                }
            }
        }
    }
    let mut str_fields: Vec<(String, String)> = vec![];
    if let TypedPattern::Object { fields, .. } = tp {
        for f in fields {
            if let Some(TypedExpr::StringLit(lit, _, _)) = f.value_pattern.as_deref() {
                str_fields.push((f.key.clone(), lit.clone()));
            }
        }
    }
    let by_type = object_pattern_decided_by_type(static_ty, tp, &required_fields, &str_fields);
    let mut cond = builder.alloc_temp(Type::Bool);
    let mut layouts = Vec::new();
    if !required_fields.is_empty() && !by_type {
        layouts = record_layouts(static_ty, &[]);
    }
    // A test that a field is a String, binding nothing, is part of the probe.
    let string_fields: Vec<String> = match tp {
        TypedPattern::Object { fields, .. } => fields.iter().filter(|f| tests_for_string(f)).map(|f| f.key.clone()).collect(),
        _ => Vec::new(),
    };
    builder.emit(Instruction::HasPattern {
        dst: cond,
        val: actual_scrut,
        pattern: HasDesc { required_fields, require_object: matches!(tp, TypedPattern::Object { .. }), str_fields: str_fields.clone(), string_fields, by_type, layouts },
    });
    // For object fields with a value constraint (e.g. `{ "type": "success" }`), also require
    // scrut[key] == literal, AND-ed into the condition. The transient comparison temps (boxed
    // literal, fetched field) are scoped so they're released in THIS test block — not at the
    // enclosing scope exit, which a per-arm test block does not dominate.
    if let TypedPattern::Object { fields, .. } = tp {
        let obj_ty = builder.temp_types.get(&actual_scrut).cloned().unwrap_or(json_ty.clone());
        for field in fields {
            // Type-name sub-pattern (`{ "c": Int32 }`): fetch the field and run the `is T` test.
            if let Some(tt) = field.type_test.as_ref().filter(|_| !tests_for_string(field)) {
                let got = builder.alloc_temp(json_ty.clone());
                let key_temp = builder.const_temp(Const::Str(field.key.clone()));
                builder.emit(Instruction::Index {
                    dst: got, object: actual_scrut, key: key_temp,
                    obj_ty: obj_ty.clone(), key_ty: Type::Str, result_ty: json_ty.clone(),
                    nonneg: false,
                    proven_inbounds: false,
                });
                // Fresh +1 boxed fetch: released with this test's scope.
                let test = match &**tt {
                    // `is Error` desugars to an object discriminant pattern: test the fetched
                    // field with the full object-pattern lowering.
                    TypedPattern::Object { .. } => match lower_object_pattern_test(tt, got, &json_ty, false, builder, ctx) {
                        PatternTest::Cond(c) => c,
                        PatternTest::Always => builder.const_temp(Const::Bool(true)),
                    },
                    // Nested array sub-pattern (`{ "p": [a, b] }`): shape + element sub-tests.
                    TypedPattern::Array { elements, rest, .. } => {
                        match lower_array_pattern_test(elements, rest.is_some(), got, builder, ctx) {
                            PatternTest::Cond(c) => c,
                            PatternTest::Always => builder.const_temp(Const::Bool(true)),
                        }
                    }
                    TypedPattern::TypeCheckDeep(target, named_defs, _) => {
                        let dst = builder.alloc_temp(Type::Bool);
                        builder.emit(Instruction::MatchesSchema {
                            dst, val: got, target: target.clone(), named_defs: named_defs.clone(), deferred: true,
                        });
                        builder.deferred_narrowing = true;
                        dst
                    }
                    other => {
                        let (check_ty, _) = pattern_type_check(other);
                        let dst = builder.alloc_temp(Type::Bool);
                        builder.emit(Instruction::IsType { dst, val: got, ty: check_ty });
                        dst
                    }
                };
                let combined = builder.alloc_temp(Type::Bool);
                builder.emit(Instruction::Binary {
                    dst: combined, op: BinOp::And, lhs: cond, rhs: test,
                    operand_ty: Type::Bool, ty: Type::Bool,
                });
                cond = combined;
            }
            if let Some(vp) = field.value_pattern.as_ref().filter(|_| !str_fields.iter().any(|(k, _)| *k == field.key)) {
                let lit_ty = vp.ty();
                let lit_raw = lower_expr(vp, builder, ctx);
                let lit = box_to_json(lit_raw, &lit_ty, builder);
                // got = actual_scrut[key]
                let key_temp = builder.const_temp(Const::Str(field.key.clone()));
                let got = builder.alloc_temp(json_ty.clone());
                builder.emit(Instruction::Index {
                    dst: got, object: actual_scrut, key: key_temp,
                    obj_ty: obj_ty.clone(), key_ty: Type::Str, result_ty: json_ty.clone(),
                nonneg: false,
                proven_inbounds: false,
                });
                let eq = builder.alloc_temp(Type::Bool);
                builder.emit(Instruction::Binary {
                    dst: eq, op: BinOp::Eq, lhs: got, rhs: lit,
                    operand_ty: json_ty.clone(), ty: Type::Bool,
                });
                let combined = builder.alloc_temp(Type::Bool);
                builder.emit(Instruction::Binary {
                    dst: combined, op: BinOp::And, lhs: cond, rhs: eq,
                    operand_ty: Type::Bool, ty: Type::Bool,
                });
                cond = combined;
            }
        }
    }
    // `cond` is a Bool (not RC), so it survives the scope pop. The transient RC temps
    // (literal strings, fetched fields, and the materialized SumNode object if any) are released.
    PatternTest::Cond(cond)
}

/// A boxed (AnyVal / union) value whose field reads are codegen's tag-dispatch union read. A sum is a
/// `*SumNode` read by offset, not a box. Shared by `val` destructuring and match patterns (#554).
pub(crate) fn is_boxed_receiver(ty: &Type) -> bool {
    is_union_ty(ty) && !crate::repr::sum_type_eligible(ty)
}

/// Lower `scrut["key"]` at `result_ty` exactly as the expression would be, through a scratch slot
/// naming the scrutinee temp, so a pattern read follows `Index`'s ownership rules (#554).
pub(crate) fn lower_scrut_index(scrut: Temp, scrut_ty: &Type, key: &str, result_ty: &Type, builder: &mut FuncBuilder, ctx: &mut LowerCtx) -> Temp {
    const SCRUT_SLOT: usize = usize::MAX;
    let prev = builder.slots.insert(SCRUT_SLOT, scrut);
    let idx = TypedExpr::Index {
        object: Box::new(TypedExpr::LocalGet { slot: SCRUT_SLOT, ty: scrut_ty.clone(), span: lin_common::Span::dummy() }),
        key: Box::new(TypedExpr::StringLit(key.to_string(), Type::Str, lin_common::Span::dummy())),
        result_type: result_ty.clone(),
        span: lin_common::Span::dummy(),
    };
    let t = lower_expr(&idx, builder, ctx);
    match prev {
        Some(p) => builder.slots.insert(SCRUT_SLOT, p),
        None => builder.slots.remove(&SCRUT_SLOT),
    };
    t
}

/// After a pattern test succeeds, bind pattern variables into slots.
pub(crate) fn lower_match_bindings(
    pattern: &TypedMatchPattern,
    scrut: Temp,
    builder: &mut FuncBuilder,
    ctx: &mut LowerCtx,
) {
    let typed_pattern = match pattern {
        TypedMatchPattern::Is(tp) | TypedMatchPattern::Has(tp) => tp,
        TypedMatchPattern::Else => return,
    };
    lower_typed_pattern_bindings(typed_pattern, scrut, builder, ctx);
}

/// True if some variant of the sum `scrut_ty` the object pattern can select stores `key` as a type other than
/// `bound`, so that the binding cannot be the variant's slot read in place.
fn assembled_from_variants(scrut_ty: &Type, key: &str, bound: &Type, pat_fields: &[TypedPatternField]) -> bool {
    let Type::Union(variants) = scrut_ty else { return false };
    let resolve = |t: &Type| match t {
        Type::Named(n) => Type::unique_sum_alias_body(n).unwrap_or_else(|| t.clone()),
        _ => t.clone(),
    };
    let bound = Type::sum_canon(bound);
    variants.iter().any(|v| {
        let Type::Object { fields, .. } = v else { return false };
        let selected = pat_fields.iter().all(|pf| match (pf.value_pattern.as_deref(), fields.get(&pf.key)) {
            (Some(TypedExpr::StringLit(lit, ..)), Some(Type::StrLit(s))) => s == lit,
            _ => true,
        });
        selected && fields.get(key).is_some_and(|t| Type::sum_canon(&resolve(t)) != bound)
    })
}

pub(crate) fn lower_typed_pattern_bindings(
    pattern: &TypedPattern,
    scrut: Temp,
    builder: &mut FuncBuilder,
    ctx: &mut LowerCtx,
) {
    match pattern {
        TypedPattern::Binding(slot, ty, _) => {
            // The match scrutinee is boxed to AnyVal/union (`box_to_json` at match entry).
            // If this binding has a CONCRETE type (e.g. `is n` where n: Int32), binding it
            // directly to the boxed pointer would later reinterpret the pointer as the
            // scalar (ptrtoint) — so a guard like `when n > 5` compares a heap address, not
            // the value, and is effectively always true. Unbox via Coerce when the
            // scrutinee is boxed but the binding is concrete; a plain Bind (alias) is
            // correct when types already match (e.g. an AnyVal scrutinee bound to AnyVal).
            // KEEP: if the scrutinee temp has no recorded type (internal invariant violation), treat it
            // as AnyVal so Coerce/Bind proceeds safely rather than panicking on a missing entry.
            let scrut_ty = builder.temp_types.get(&scrut).cloned().unwrap_or(Type::TypeVar(u32::MAX));
            let t = builder.alloc_temp(ty.clone());
            if is_union_ty(&scrut_ty) && !is_union_ty(ty) {
                let scrut_ty_for_bind = scrut_ty.clone();
                builder.emit(Instruction::Coerce {
                    dst: t, src: scrut, from_ty: scrut_ty, to_ty: ty.clone(),
                });
                // Unboxing (Coerce) does NOT add a reference — the narrowed concrete value aliases
                // the scrutinee box's inner payload. For a CONCRETE RC binding (an Object/Array/Map/
                // String narrowed out of a `T | Null` union, e.g. `match trip is Trip => trip`), the
                // binding must own its own reference: otherwise passing it on (e.g. storing it into a
                // container that later releases it) over-decrements the shared payload while the
                // union's true owner still holds it — a use-after-free. Mirror the global narrowed
                // read at lower.rs ~2891: retain the inner in place + register owned so it is freed
                // at scope exit. (An owning read is a no-op for scalars, so the `is n: Int32` case is
                // unaffected.)
                // A boxed union narrowed to a `T | Null` sealed record is a FRESH +1 projection
                // (`nr_proj`), like `narrowed_to_sealed`: own it without a further retain (#137).
                let owned = if is_fresh_nr_projection(&scrut_ty_for_bind, ty) {
                    t
                } else {
                    t
                };
                builder.slots.insert(*slot, owned);
                return;
            } else {
                builder.emit(Instruction::Bind { dst: t, src: scrut, ty: ty.clone() });
            }
            builder.slots.insert(*slot, t);
        }
        TypedPattern::Object { fields, rest, .. } => {
            // KEEP: same defensive fallback — the scrutinee type drives FieldGet dispatch; AnyVal
            // causes a tagged lin_map_get path which is safe even if slower.
            let mut scrut = scrut;
            let mut scrut_ty = builder.temp_types.get(&scrut).cloned().unwrap_or(Type::TypeVar(u32::MAX));
            // A raw nullable record scrutinee that passed the non-null test is the record itself (same pointer).
            if is_nullable_sealed_record(&scrut_ty) || crate::repr::is_named_nullable_union(&scrut_ty) {
                if let Some(inner) = nr_simple_object_pattern(pattern, &scrut_ty) {
                    // Same pointer: a borrowed alias of the scrutinee, so it carries no ownership of its own.
                    let narrowed = builder.alloc_temp(inner.clone());
                    builder.emit(Instruction::Bind { dst: narrowed, src: scrut, ty: inner.clone() });
                    scrut = narrowed;
                    scrut_ty = inner;
                }
            }
            for field in fields {
                // A recursive sum's child field is typed by its alias reference (`Named`); read it as the sum itself.
                let resolved_field;
                let field = match &field.ty {
                    Type::Named(n) => match Type::unique_sum_alias_body(n) {
                        Some(body) => {
                            let mut f = field.clone();
                            f.ty = body;
                            resolved_field = f;
                            &resolved_field
                        }
                        None => field,
                    },
                    _ => field,
                };
                // A nullable sealed-record field (`R | Null`, incl. a recursive record's unrolled `next`) read off a BOXED
                // scrutinee: the boxed read hands back an owned `TaggedVal` box, never the raw nullable struct pointer the
                // binding's type implies (a box read as a record, #538). Read it boxed (an owned `obj[key]` box), and
                // project it into a fresh +1 struct (or null) the arm owns, as an `is x: R | Null` binding does.
                if let Some(slot) = field.binding_slot.filter(|_| {
                    (is_union_ty(&scrut_ty) && is_nullable_sealed_record(&field.ty))
                        // A sum-typed child of a boxed scrutinee (a match with a `...rest` arm keeps the box): the box is projected to the
                        // sum's packed node, not read as one (#709).
                        || (is_boxed_receiver(&scrut_ty) && (crate::repr::sum_type_eligible(&field.ty) || is_nullable_sum(&field.ty)))
                        // A sum type assembled from several variants' fields: those hold records, not its node.
                        || ((crate::repr::sum_type_eligible(&field.ty) || is_nullable_sum(&field.ty))
                            && assembled_from_variants(&scrut_ty, &field.key, &field.ty, fields))
                }) {
                    let json_ty = Type::TypeVar(u32::MAX);
                    let key = builder.const_temp(Const::Str(field.key.clone()));
                    let boxed = builder.alloc_temp(json_ty.clone());
                    builder.emit(Instruction::Index {
                        dst: boxed,
                        object: scrut,
                        key,
                        obj_ty: scrut_ty.clone(),
                        key_ty: Type::Str,
                        result_ty: json_ty.clone(),
                        nonneg: false,
                        proven_inbounds: false,
                    });
                    let t = builder.alloc_temp(field.ty.clone());
                    builder.emit(Instruction::Coerce { dst: t, src: boxed, from_ty: json_ty, to_ty: field.ty.clone() });
                    builder.slots.insert(slot, t);
                } else if let Some(slot) = field.binding_slot {
                    // #554: a field of a boxed (AnyVal / union) scrutinee is codegen's tag-dispatch union
                    // read, a fresh +1 for a boxed or heap result: lower the `scrut["k"]` it is, under
                    // `Index`'s own ownership rules (a `FieldGet` is a borrowed read: it leaked).
                    let t = if is_boxed_receiver(&scrut_ty) {
                        lower_scrut_index(scrut, &scrut_ty, &field.key, &field.ty, builder, ctx)
                    } else {
                        let t = builder.alloc_temp(field.ty.clone());
                        builder.emit(Instruction::FieldGet {
                            dst: t,
                            object: scrut,
                            field: field.key.clone(),
                            obj_ty: scrut_ty.clone(),
                            result_ty: field.ty.clone(),
                        });
                        // #82: a field read out of a string-keyed map's TaggedVal slot is a BORROWED
                        // interior value (a sealed record / RC payload aliasing the map). The binding
                        // must own its own reference, or returning/storing it outlives the scrutinee.
                        let is_map_scrut = match &scrut_ty {
                            Type::Map { key, .. } => !key.is_integer(),
                            Type::Union(vs) => vs.iter().any(|v| matches!(v, Type::Map { key, .. } if !key.is_integer())),
                            _ => false,
                        };
                        if is_map_scrut && !is_union_ty(&field.ty) { t } else { t }
                    };
                    builder.slots.insert(slot, t);
                }
                // Nested object/array sub-pattern: bind its names from the fetched field value.
                if let Some(sub) = &field.type_test {
                    if matches!(&**sub, TypedPattern::Object { .. } | TypedPattern::Array { .. }) {
                        let json_ty = Type::TypeVar(u32::MAX);
                        let t = if is_boxed_receiver(&scrut_ty) {
                            // A boxed scrutinee's field is the owned `scrut["k"]` box (#554), not a borrowed view.
                            lower_scrut_index(scrut, &scrut_ty, &field.key, &json_ty, builder, ctx)
                        } else {
                            // Off a sum node a child sum is read as its node, and a container is boxed by
                            // an explicit conversion: a read typed `AnyVal` would take the node for a box,
                            // or box the container unseen so nothing frees it.
                            let off_node = crate::repr::sum_type_eligible(&scrut_ty) || is_nullable_sum(&scrut_ty);
                            let read_ty = match &field.ty {
                                ty @ (Type::Array(_) | Type::FixedArray(_) | Type::Object { .. } | Type::Map { .. }) if off_node => ty.clone(),
                                ty if off_node && (crate::repr::sum_type_eligible(ty) || is_nullable_sum(ty)) => ty.clone(),
                                _ => json_ty.clone(),
                            };
                            let read = builder.alloc_temp(read_ty.clone());
                            builder.emit(Instruction::FieldGet {
                                dst: read,
                                object: scrut,
                                field: field.key.clone(),
                                obj_ty: scrut_ty.clone(),
                                result_ty: read_ty.clone(),
                            });
                            // The arm's test proved a nullable child present: the same node, as the sum.
                            match crate::repr::nullable_sum(&read_ty) {
                                Some(sum_ty) => {
                                    let node = builder.alloc_temp(sum_ty.clone());
                                    builder.emit(Instruction::Coerce { dst: node, src: read, from_ty: read_ty, to_ty: sum_ty });
                                    node
                                }
                                // Released at the arm's scope exit.
                                None => box_to_json(read, &read_ty, builder),
                            }
                        };
                        lower_typed_pattern_bindings(sub, t, builder, ctx);
                    }
                }
            }
            // `...rest` binds a new object with all fields except the matched ones.
            if let Some(rest_slot) = rest {
                let rest_ty = Type::TypeVar(u32::MAX);
                // A raw sum node (`S`, or a raw `S | Null`, PERFORMANCE.md § Nullable sums) is a `*SumNode`, not a box or a
                // map: `ObjectRest` would read it as a `TaggedVal`. Materialise it to a boxed map first,
                // as `lower_object_pattern_test` does for the arm's test.
                let (src, src_ty) = if crate::repr::sum_type_eligible(&scrut_ty) || is_nullable_sum(&scrut_ty) {
                    let m = builder.alloc_temp(rest_ty.clone());
                    builder.emit(Instruction::Coerce { dst: m, src: scrut, from_ty: scrut_ty.clone(), to_ty: rest_ty.clone() });
                    (m, rest_ty.clone())
                } else {
                    (scrut, scrut_ty.clone())
                };
                let dst = builder.alloc_temp(rest_ty.clone());
                builder.emit(Instruction::ObjectRest {
                    dst,
                    src,
                    src_ty,
                    exclude: fields.iter().map(|f| f.key.clone()).collect(),
                });
                builder.slots.insert(*rest_slot, dst);
            }
        }
        TypedPattern::Array { elements, rest, rest_ty: pat_rest_ty, .. } => {
            // The scrutinee's static type (often AnyVal/union for match arms) drives whether
            // codegen must unbox it before indexing.
            // KEEP: same defensive fallback — AnyVal causes tagged Index path which is safe.
            let scrut_ty = builder.temp_types.get(&scrut).cloned().unwrap_or(Type::TypeVar(u32::MAX));
            for (i, elem_pat) in elements.iter().enumerate() {
                // Literal / type-test / wildcard elements bind nothing: nothing to fetch.
                if matches!(
                    elem_pat,
                    TypedPattern::Literal(_) | TypedPattern::TypeCheck(..) | TypedPattern::TypeCheckDeep(..) | TypedPattern::Wildcard(_)
                ) {
                    continue;
                }
                let idx_temp = builder.const_temp(Const::Int(i as i64, Type::Int64));
                // We need the element type; infer from the pattern.
                let elem_ty = match elem_pat {
                    // A nested object/array sub-pattern reads the element as a boxed value and
                    // recurses; its own bindings do the typed unboxing.
                    TypedPattern::Object { .. } | TypedPattern::Array { .. } => Type::TypeVar(u32::MAX),
                    // A sum-typed element binding is read from the (boxed) array as a box and projected to the
                    // sum's packed node below: the packed type is not a box and cannot be indexed directly.
                    TypedPattern::Binding(_, bty, _) if crate::repr::sum_type_eligible(bty) || is_nullable_sum(bty) => {
                        Type::TypeVar(u32::MAX)
                    }
                    _ => pattern_elem_type(elem_pat),
                };
                let sum_bind_ty = match elem_pat {
                    TypedPattern::Binding(_, bty, _) if matches!(elem_ty, Type::TypeVar(u32::MAX)) && (crate::repr::sum_type_eligible(bty) || is_nullable_sum(bty)) => Some(bty.clone()),
                    _ => None,
                };
                let elem_t = builder.alloc_temp(elem_ty.clone());
                builder.emit(Instruction::Index {
                    dst: elem_t,
                    object: scrut,
                    key: idx_temp,
                    obj_ty: scrut_ty.clone(),
                    key_ty: Type::Int64,
                    result_ty: elem_ty,
                nonneg: false,
                proven_inbounds: false,
                });
                if matches!(elem_pat, TypedPattern::Object { .. } | TypedPattern::Array { .. }) {
                    // Fresh +1 boxed fetch: released at the arm's scope exit.
                }
                // An element binding (`is [x]`, also `_`) IS the fetched element, already at the
                // binding's type: name the fetch, like an object field binding. An alias `Bind`
                // of it whose result is never used (an unused `x` or `_`) was dead, so the
                // fetch's release was placed before it: a read after release (#502).
                if let TypedPattern::Binding(slot, _, _) = elem_pat {
                    if let Some(bty) = sum_bind_ty {
                        let node = builder.alloc_temp(bty.clone());
                        builder.emit(Instruction::Coerce { dst: node, src: elem_t, from_ty: Type::TypeVar(u32::MAX), to_ty: bty });
                        builder.slots.insert(*slot, node);
                    } else {
                        builder.slots.insert(*slot, elem_t);
                    }
                    continue;
                }
                lower_typed_pattern_bindings(elem_pat, elem_t, builder, ctx);
            }
            // `...rest` binds the remaining elements as a new array (slice from N onward).
            if let Some(rest_slot) = rest {
                // `arr_raw` is the scrutinee viewed as a raw AnyVal[] (for length + slicing only);
                // the result's type is the pattern's `rest_ty` (below).
                let rest_ty = Type::Array(Box::new(Type::TypeVar(u32::MAX)));
                let start = builder.const_temp(Const::Int(elements.len() as i64, Type::Int64));
                // scrut is a boxed AnyVal array; unbox to a raw array for length + slicing.
                let arr_raw = builder.alloc_temp(rest_ty.clone());
                builder.emit(Instruction::Coerce {
                    dst: arr_raw, src: scrut, from_ty: scrut_ty.clone(), to_ty: rest_ty.clone(),
                });
                let len = builder.alloc_temp(Type::Int64);
                builder.emit(Instruction::CallIntrinsic {
                    dst: len, intrinsic: Intrinsic::Length, args: vec![arr_raw], ret_ty: Type::Int64,
                });
                // The binding's static type (`pat_rest_ty`, e.g. Int32[]) decides the physical
                // layout; `lin_array_slice_as` checks the source's real layout and converts.
                let rest_ty = pat_rest_ty.clone();
                let tag = builder.const_temp(Const::Int(super::stmt::rest_elem_tag(&rest_ty) as i64, Type::UInt8));
                let dst = builder.alloc_temp(rest_ty.clone());
                builder.emit(Instruction::Call {
                    dst,
                    callee: CallTarget::Named("lin_array_slice_as".to_string()),
                    args: vec![arr_raw, start, len, tag],
                    ret_ty: rest_ty.clone(),
                });
                builder.slots.insert(*rest_slot, dst);
            }
        }
        TypedPattern::TypeCheck(_, _)
        | TypedPattern::TypeCheckDeep(_, _, _)
        | TypedPattern::Literal(_)
        | TypedPattern::Wildcard(_) => {
            // No bindings.
        }
    }
}

pub(crate) fn pattern_elem_type(pattern: &TypedPattern) -> Type {
    match pattern {
        TypedPattern::Binding(_, ty, _) => ty.clone(),
        TypedPattern::TypeCheck(ty, _) => ty.clone(),
        TypedPattern::TypeCheckDeep(ty, _, _) => ty.clone(),
        _ => Type::Null,
    }
}

/// True if `t` is `Null` or a union with a `Null` member (the only forms that make a bare
/// variable sub-pattern irrefutable; deliberately not `AnyVal`/aliases).
fn ty_admits_null(t: &Type) -> bool {
    match t {
        Type::Null => true,
        Type::Union(vs) => vs.iter().any(ty_admits_null),
        _ => false,
    }
}
