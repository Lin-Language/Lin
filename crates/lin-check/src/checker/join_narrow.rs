//! A join of a hidden record parameter with a fresh record, bound to a local that is only ever read
//! by constant key, cannot lose a write. Each read is pushed into the two branches, with the
//! condition and the fresh record's field values saved when the join is evaluated:
//! `val p = if c then a else { "k": v }` and `p["k"]` become `val c0 = c`, `val v0 = v` and
//! `if c0 then a["k"] else v0`. The parameter is read live, so a later write to the caller's record
//! is seen, and nothing is copied or boxed.

use crate::typed_ir::*;
use crate::types::Type;
use std::collections::HashSet;

type Alloc<'a> = &'a mut dyn FnMut(&str, Type) -> usize;

pub(crate) fn narrow_read_only_joins(body: &mut TypedExpr, alloc: Alloc) {
    let mut assigned = HashSet::new();
    collect_assigned(body, &mut assigned);
    narrow(body, &assigned, alloc);
}

fn collect_assigned(e: &mut TypedExpr, out: &mut HashSet<usize>) {
    if let TypedExpr::LocalSet { slot, .. } = e {
        out.insert(*slot);
    }
    for_each_child_mut(e, &mut |c| collect_assigned(c, out));
}

fn narrow(e: &mut TypedExpr, assigned: &HashSet<usize>, alloc: Alloc) {
    for_each_child_mut(e, &mut |c| narrow(c, assigned, &mut *alloc));
    let TypedExpr::Block { stmts, expr, .. } = e else { return };
    let mut i = 0;
    while i < stmts.len() {
        let (head, rest) = stmts.split_at_mut(i + 1);
        let Some(plan) = plan(&mut head[i], rest, expr, assigned) else {
            i += 1;
            continue;
        };
        let span = match &head[i] {
            TypedStmt::Val { span, .. } => *span,
            _ => unreachable!(),
        };
        let cond_slot = alloc("__join_cond", Type::Bool);
        let field_slots: Vec<(String, usize, Type)> =
            plan.fresh.iter().map(|(k, v)| (k.clone(), alloc("__join_field", v.ty()), v.ty())).collect();
        for s in rest.iter_mut() {
            for_each_child_stmt_mut(s, &mut |c| rewrite_reads(&plan, cond_slot, &field_slots, c));
        }
        rewrite_reads(&plan, cond_slot, &field_slots, expr);
        let mut lets = vec![TypedStmt::Val { slot: cond_slot, name: None, value: plan.cond, ty: Type::Bool, annotated: false, span }];
        for ((_, v), (_, slot, ty)) in plan.fresh.into_iter().zip(field_slots.iter()) {
            lets.push(TypedStmt::Val { slot: *slot, name: None, value: v, ty: ty.clone(), annotated: false, span });
        }
        let n = lets.len();
        stmts.splice(i..=i, lets);
        i += n;
    }
}

struct Plan {
    slot: usize,
    cond: TypedExpr,
    param: TypedExpr,
    param_in_then: bool,
    fresh: Vec<(String, TypedExpr)>,
}

fn plan(stmt: &mut TypedStmt, rest: &mut [TypedStmt], tail: &mut TypedExpr, assigned: &HashSet<usize>) -> Option<Plan> {
    let TypedStmt::Val { slot, value, .. } = stmt else { return None };
    let TypedExpr::If { cond, then_br, else_br, result_type: Type::Union(ms), .. } = value else { return None };
    if ms.len() != 2 {
        return None;
    }
    let (param, fresh, param_in_then) = match (then_br.as_ref(), else_br.as_ref()) {
        (p @ TypedExpr::LocalGet { .. }, f @ TypedExpr::MakeObject { .. }) => (p, f, true),
        (f @ TypedExpr::MakeObject { .. }, p @ TypedExpr::LocalGet { .. }) => (p, f, false),
        _ => return None,
    };
    let TypedExpr::LocalGet { slot: param_slot, ty: param_ty, .. } = param else { return None };
    if assigned.contains(param_slot) {
        return None;
    }
    let Some(Type::Object { fields: declared, .. }) = crate::compat::record_bound_of(param_ty) else { return None };
    let TypedExpr::MakeObject { fields, spreads, computed_fields, .. } = fresh else { return None };
    if !spreads.is_empty() || !computed_fields.is_empty() || !fields.iter().all(|(_, v)| is_trivial(v)) {
        return None;
    }
    if fields.len() != declared.len() || !fields.iter().all(|(k, v)| declared.get(k) == Some(&v.ty())) {
        return None;
    }
    let mut reads = Vec::new();
    let mut ok = true;
    for s in rest.iter_mut() {
        for_each_child_stmt_mut(s, &mut |c| ok &= collect_reads(*slot, c, &mut reads));
    }
    ok &= collect_reads(*slot, tail, &mut reads);
    if !ok || !reads.iter().all(|(k, t)| declared.get(k) == Some(t)) {
        return None;
    }
    Some(Plan { slot: *slot, cond: cond.as_ref().clone(), param: param.clone(), param_in_then, fresh: fields.clone() })
}

fn is_trivial(e: &TypedExpr) -> bool {
    matches!(
        e,
        TypedExpr::LocalGet { .. }
            | TypedExpr::StringLit(..)
            | TypedExpr::IntLit(..)
            | TypedExpr::FloatLit(..)
            | TypedExpr::BoolLit(..)
            | TypedExpr::NullLit(..)
    )
}

fn is_read_of(slot: usize, e: &TypedExpr) -> Option<(&str, &Type)> {
    match e {
        TypedExpr::Index { object, key, result_type, .. } => match (object.as_ref(), key.as_ref()) {
            (TypedExpr::LocalGet { slot: s, .. }, TypedExpr::StringLit(k, _, _)) if *s == slot => Some((k.as_str(), result_type)),
            _ => None,
        },
        _ => None,
    }
}

fn collect_reads(slot: usize, e: &mut TypedExpr, reads: &mut Vec<(String, Type)>) -> bool {
    if let Some((k, t)) = is_read_of(slot, e) {
        reads.push((k.to_string(), t.clone()));
        return true;
    }
    match e {
        TypedExpr::LocalGet { slot: s, .. } => *s != slot,
        TypedExpr::Function { captures, .. } if captures.iter().any(|c| c.outer_slot == slot) => false,
        _ => {
            let mut ok = true;
            for_each_child_mut(e, &mut |c| ok &= collect_reads(slot, c, reads));
            ok
        }
    }
}

fn rewrite_reads(plan: &Plan, cond_slot: usize, fields: &[(String, usize, Type)], e: &mut TypedExpr) {
    for_each_child_mut(e, &mut |c| rewrite_reads(plan, cond_slot, fields, c));
    let Some((key, _)) = is_read_of(plan.slot, e) else { return };
    let key = key.to_string();
    let TypedExpr::Index { key: key_expr, result_type, span, .. } = e else { return };
    let (span, result_type, key_expr) = (*span, result_type.clone(), key_expr.clone());
    let Some((_, fslot, fty)) = fields.iter().find(|(k, _, _)| *k == key) else { return };
    let from_param = TypedExpr::Index { object: Box::new(plan.param.clone()), key: key_expr, result_type: result_type.clone(), span };
    let from_fresh = TypedExpr::LocalGet { slot: *fslot, ty: fty.clone(), span };
    let (then_br, else_br) = if plan.param_in_then { (from_param, from_fresh) } else { (from_fresh, from_param) };
    let cond = TypedExpr::LocalGet { slot: cond_slot, ty: Type::Bool, span };
    *e = TypedExpr::If { cond: Box::new(cond), then_br: Box::new(then_br), else_br: Box::new(else_br), result_type, span };
}
