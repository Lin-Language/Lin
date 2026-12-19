//! A join of a hidden record parameter with a fresh record, bound to a local that is only ever read
//! by constant key, cannot lose a write. It is typed at the declared record instead of a union of
//! records, so reading it costs what reading a plain record costs.

use crate::typed_ir::*;
use crate::types::Type;

pub(crate) fn narrow_read_only_joins(e: &mut TypedExpr) {
    for_each_child_mut(e, &mut |c| narrow_read_only_joins(c));
    if let TypedExpr::Block { stmts, expr, .. } = e {
        for i in 0..stmts.len() {
            let (head, rest) = stmts.split_at_mut(i + 1);
            let TypedStmt::Val { slot, value, ty, .. } = &mut head[i] else { continue };
            let Some(declared) = narrowed_type(value) else { continue };
            if !only_read_by_key(*slot, rest, expr) {
                continue;
            }
            retype_join(value, &declared);
            *ty = declared.clone();
            for s in rest.iter_mut() {
                for_each_child_stmt_mut(s, &mut |c| retype_uses(*slot, c, &declared));
            }
            retype_uses(*slot, expr, &declared);
        }
    }
}

/// The declared record the join narrows to: a hidden parameter against a fresh record with exactly
/// the declared fields.
fn narrowed_type(value: &TypedExpr) -> Option<Type> {
    let TypedExpr::If { then_br, else_br, result_type: Type::Union(ms), .. } = value else { return None };
    if ms.len() != 2 {
        return None;
    }
    let (param_br, fresh_br) = match (then_br.as_ref(), else_br.as_ref()) {
        (TypedExpr::LocalGet { ty, .. }, other) | (other, TypedExpr::LocalGet { ty, .. }) if crate::compat::record_bound_of(ty).is_some() => (ty.clone(), other),
        _ => return None,
    };
    let Some(Type::Object { fields, .. }) = crate::compat::record_bound_of(&param_br) else { return None };
    let declared = Type::object_sealing(fields.clone());
    match (&declared, fresh_br.ty()) {
        (Type::Object { fields: df, .. }, Type::Object { fields: ff, .. }) if *df == ff && matches!(fresh_br, TypedExpr::MakeObject { .. }) => Some(declared),
        _ => None,
    }
}

fn retype_join(value: &mut TypedExpr, declared: &Type) {
    if let TypedExpr::If { then_br, else_br, result_type, .. } = value {
        *result_type = declared.clone();
        for b in [then_br, else_br] {
            if let TypedExpr::LocalGet { ty, span, .. } = b.as_ref() {
                let (from, span) = (ty.clone(), *span);
                let inner = std::mem::replace(b.as_mut(), TypedExpr::NullLit(span));
                **b = TypedExpr::Coerce { expr: Box::new(inner), from, to: declared.clone(), span };
            }
        }
    }
}

fn retype_uses(slot: usize, e: &mut TypedExpr, declared: &Type) {
    if let TypedExpr::LocalGet { slot: s, ty, .. } = e {
        if *s == slot {
            *ty = declared.clone();
        }
    }
    for_each_child_mut(e, &mut |c| retype_uses(slot, c, declared));
}

fn only_read_by_key(slot: usize, rest: &mut [TypedStmt], tail: &mut TypedExpr) -> bool {
    let mut ok = true;
    for s in rest.iter_mut() {
        if !matches!(s, TypedStmt::Val { .. } | TypedStmt::Var { .. } | TypedStmt::Expr(_)) {
            let mut any = false;
            for_each_child_stmt_mut(s, &mut |c| any |= mentions(slot, c));
            if any {
                return false;
            }
        }
        for_each_child_stmt_mut(s, &mut |c| ok &= reads_only(slot, c));
    }
    ok && reads_only(slot, tail)
}

fn mentions(slot: usize, e: &mut TypedExpr) -> bool {
    let mut found = matches!(e, TypedExpr::LocalGet { slot: s, .. } if *s == slot);
    for_each_child_mut(e, &mut |c| found |= mentions(slot, c));
    found
}

fn reads_only(slot: usize, e: &mut TypedExpr) -> bool {
    match e {
        TypedExpr::LocalGet { slot: s, .. } => *s != slot,
        TypedExpr::Index { object, key, .. } if matches!(key.as_ref(), TypedExpr::StringLit(..)) && matches!(object.as_ref(), TypedExpr::LocalGet { slot: s, .. } if *s == slot) => true,
        TypedExpr::Function { captures, .. } if captures.iter().any(|c| c.outer_slot == slot) => false,
        _ => {
            let mut ok = true;
            for_each_child_mut(e, &mut |c| ok &= reads_only(slot, c));
            ok
        }
    }
}
