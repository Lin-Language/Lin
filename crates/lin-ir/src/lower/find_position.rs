//! `findIndex` and `findLastIndex` with a predicate written at the call: the walk the library
//! function makes, with the predicate in the loop's own body, so that a record is read from the list
//! in place.

use super::*;
use crate::lower::from_entries::returns_early;
use lin_check::typed_ir::Capture;

/// The call `func(args)` rewritten to a `var` and a walk that sets it.
pub(crate) fn rewrite_find_position(
    func: &TypedExpr,
    args: &[TypedExpr],
    result_type: &Type,
    span: lin_common::Span,
    builder: &mut FuncBuilder,
    ctx: &mut LowerCtx,
) -> Option<TypedExpr> {
    let name = callee(func, builder, ctx)?;
    let [list, predicate] = args else { return None };
    let Type::Array(elem) = list.ty() else { return None };
    // The walk, and whether it stops at the first match.
    let (walk, first) = match name.as_str() {
        "findIndex" => ("lin_some", true),
        "findLastIndex" => ("lin_for", false),
        _ => return None,
    };
    let TypedExpr::Function { params, body, captures, lambda_id, .. } = predicate else { return None };
    if body.ty() != Type::Bool || returns_early(body) || params.first().map(|p| &p.ty) != Some(&*elem) {
        return None;
    }
    let mut params = params.clone();
    let found = ctx.fresh_slot();
    ctx.mutable_cell_slots.insert(found);
    let read = |slot, ty: &Type| TypedExpr::LocalGet { slot, ty: ty.clone(), span };
    if params.len() < 2 {
        params.push(TypedParam { slot: ctx.fresh_slot(), name: String::new(), ty: Type::Int32, default: None });
    }
    if params[1].ty != Type::Int32 {
        return None;
    }
    let value = read(params[1].slot, &params[1].ty);
    let set = TypedExpr::LocalSet { slot: found, value: Box::new(value), ty: result_type.clone(), span };
    let answer = |matched| {
        if first {
            TypedExpr::BoolLit(matched, span)
        } else {
            TypedExpr::NullLit(span)
        }
    };
    let ret_type = if first { Type::Bool } else { Type::Null };
    let matched = TypedExpr::Block {
        stmts: vec![TypedStmt::Expr(set)],
        expr: Box::new(answer(true)),
        ty: ret_type.clone(),
        span,
    };
    let body = TypedExpr::If {
        cond: body.clone(),
        then_br: Box::new(matched),
        else_br: Box::new(answer(false)),
        result_type: ret_type.clone(),
        span,
    };
    let mut captures = captures.clone();
    captures.push(Capture { name: String::new(), outer_slot: found, is_mutable: true, ty: result_type.clone() });
    let step = TypedExpr::Function {
        thread_bound: false,
        name: None,
        params,
        body: Box::new(body),
        ret_type: ret_type.clone(),
        captures,
        span,
        lambda_id: *lambda_id,
    };
    let walked = TypedExpr::Call {
        func: Box::new(intrinsic_ref(walk, span, builder, ctx)),
        args: vec![list.clone(), step],
        result_type: ret_type,
        is_tail: false,
        partial: false,
        span,
    };
    let none = TypedExpr::IntLit(-1, Type::Int32, span);
    let stmts = vec![
        TypedStmt::Var { slot: found, name: None, value: none, ty: result_type.clone(), annotated: false, span },
        TypedStmt::Expr(walked),
    ];
    Some(TypedExpr::Block {
        stmts,
        expr: Box::new(read(found, result_type)),
        ty: result_type.clone(),
        span,
    })
}
