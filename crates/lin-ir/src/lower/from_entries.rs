//! `list.map(f).fromEntries()` with a callback that returns `[key, value]` written out: the callback
//! stores each entry in the result itself, so neither the pairs nor their list are built.
//!
//! The map is new and nothing else can reach it, so storing as the walk goes cannot be told from
//! storing after it.

use super::*;
use lin_check::typed_ir::Capture;

/// The call `func(args)` rewritten to a `for` that stores into a new map, when it is `fromEntries` of
/// such a `map`.
pub(crate) fn rewrite_from_entries(
    func: &TypedExpr,
    args: &[TypedExpr],
    result_type: &Type,
    span: lin_common::Span,
    builder: &mut FuncBuilder,
    ctx: &mut LowerCtx,
) -> Option<TypedExpr> {
    let TypedExpr::LocalGet { slot, .. } = func else { return None };
    let is_from_entries = ctx.from_entries_spec_slots.contains(slot)
        || ctx.import_fn_slots.get(slot).is_some_and(|(sym, _)| {
            sym.split('$').next() == Some("std_object_fromEntries") && !ctx.replaced_syms.contains(sym)
        });
    let [pairs] = args else { return None };
    let Type::Map { key, value, .. } = result_type else { return None };
    if !is_from_entries {
        return None;
    }
    let TypedExpr::Call { func: map, args: mapped, partial: false, .. } = peel_combinator_coerce(pairs, builder, ctx)
    else {
        return None;
    };
    let [list, callback] = mapped.as_slice() else { return None };
    if callee(map, builder, ctx).as_deref() != Some("map") || !matches!(list.ty(), Type::Array(_)) {
        return None;
    }
    let TypedExpr::Function { params, body, captures, lambda_id, .. } = callback else { return None };
    if returns_early(body) {
        return None;
    }
    let out = ctx.fresh_slot();
    let target = TypedExpr::LocalGet { slot: out, ty: result_type.clone(), span };
    let mut body = (**body).clone();
    if !store_tails(&mut body, &target, key, value, ctx) {
        return None;
    }
    ctx.effects.hide_writes_to(out);
    let mut captures = captures.clone();
    captures.push(Capture { name: String::new(), outer_slot: out, is_mutable: false, ty: result_type.clone() });
    let store = TypedExpr::Function {
        thread_bound: false,
        name: None,
        params: params.clone(),
        body: Box::new(body),
        ret_type: Type::Null,
        captures,
        span,
        lambda_id: *lambda_id,
    };
    let walk = TypedExpr::Call {
        func: Box::new(intrinsic_ref("lin_for", span, builder, ctx)),
        args: vec![list.clone(), store],
        result_type: Type::Null,
        is_tail: false,
        partial: false,
        span,
    };
    let empty = TypedExpr::MakeObject {
        fields: Vec::new(),
        spreads: Vec::new(),
        computed_fields: Vec::new(),
        order: Vec::new(),
        spread_shadows: Vec::new(),
        ty: result_type.clone(),
        span,
    };
    let stmts = vec![
        TypedStmt::Val { slot: out, name: None, value: empty, ty: result_type.clone(), annotated: false, span },
        TypedStmt::Expr(walk),
    ];
    Some(TypedExpr::Block { stmts, expr: Box::new(target), ty: result_type.clone(), span })
}

pub(crate) fn returns_early(e: &TypedExpr) -> bool {
    let mut found = matches!(e, TypedExpr::Return { .. });
    if !found && !matches!(e, TypedExpr::Function { .. }) {
        crate::monomorphize::for_each_child(e, &mut |child| found = found || returns_early(child));
    }
    found
}

/// Replace every `[k, v]` that `e` evaluates to with a store of it into `target`, `e` then being
/// `Null`. False when `e` may evaluate to anything else.
fn store_tails(e: &mut TypedExpr, target: &TypedExpr, key: &Type, value: &Type, ctx: &mut LowerCtx) -> bool {
    match e {
        TypedExpr::Coerce { expr, from: Type::FixedArray(_), to: Type::FixedArray(_), .. } => {
            let mut inner = (**expr).clone();
            let stored = store_tails(&mut inner, target, key, value, ctx);
            *e = inner;
            stored
        }
        TypedExpr::Block { expr, ty, .. } => {
            *ty = Type::Null;
            store_tails(expr, target, key, value, ctx)
        }
        TypedExpr::If { then_br, else_br, result_type, .. } => {
            *result_type = Type::Null;
            store_tails(then_br, target, key, value, ctx) && store_tails(else_br, target, key, value, ctx)
        }
        TypedExpr::Match { arms, result_type, .. } => {
            *result_type = Type::Null;
            arms.iter_mut().all(|arm| store_tails(&mut arm.body, target, key, value, ctx))
        }
        TypedExpr::MakeArray { elements, spreads, span, .. } => {
            let span = *span;
            if !spreads.is_empty() || elements.len() != 2 || elements[0].ty() != *key || elements[1].ty() != *value {
                return false;
            }
            let slots = [ctx.fresh_slot(), ctx.fresh_slot()];
            let [k, v] = slots.map(|slot| {
                let ty = if slot == slots[0] { key.clone() } else { value.clone() };
                Box::new(TypedExpr::LocalGet { slot, ty, span })
            });
            let mut stmts: Vec<TypedStmt> = std::mem::take(elements)
                .into_iter()
                .zip(slots)
                .map(|(element, slot)| {
                    let ty = element.ty();
                    TypedStmt::Val { slot, name: None, value: element, ty, annotated: false, span }
                })
                .collect();
            stmts.push(TypedStmt::Expr(TypedExpr::IndexSet {
                object: Box::new(target.clone()),
                key: k,
                value: v,
                obj_ty: target.ty(),
                span,
            }));
            *e = TypedExpr::Block { stmts, expr: Box::new(TypedExpr::NullLit(span)), ty: Type::Null, span };
            true
        }
        _ => false,
    }
}
