//! `concat` and `reverse` over `take`, `drop` and `slice` build one list: the parts are copied
//! straight from their sources instead of into lists that are dropped at once. Nothing runs between
//! taking the parts, because every operand after the first is free of side effects.
//!
//! Likewise a `flatMap` callback that takes a part of a list, or maps or filters one, builds no
//! list: the steps after the `flatMap` run over that part where it is.

use super::*;
use crate::ir::ListRange;
use crate::lower::combinator::{
    checked_elem_ty, combinator_read_elem_ty, emit_index_loop, extract_fuse_chain, fm_process,
    narrow_loop_index, read_element, stage_effects, FuseStage, LoopSource,
};

/// A `flatMap` callback body that need not build its list.
pub(crate) struct ListView<'a> {
    operand: Operand<'a>,
    stages: Vec<FuseStage>,
}

pub(crate) fn list_view<'a>(body: &'a TypedExpr, builder: &FuncBuilder, ctx: &LowerCtx) -> Option<ListView<'a>> {
    let body = match body {
        TypedExpr::Coerce { expr, from, to, .. } if from == to => expr.as_ref(),
        _ => body,
    };
    let ty = body.ty();
    if !matches!(ty, Type::Array(_)) {
        return None;
    }
    let (base, stages) = extract_fuse_chain(body, &Effects::default(), builder, ctx);
    let base_ty = base.ty();
    let operand = operand(base, &base_ty, builder, ctx)?;
    if !matches!(base_ty, Type::Array(_)) || operand.range == ListRange::Whole && stages.is_empty() {
        return None;
    }
    // A step's position counts what reached it, which only the first step reads off the loop.
    let positions_needed = stages.iter().skip(1).any(|stage| match stage {
        FuseStage::Map { params, .. } | FuseStage::Filter { params, .. } => params.len() >= 2,
        FuseStage::FlatMap { .. } => true,
    });
    // `take`, `drop` and `slice` copy before the first step runs, so no step may write the list.
    let writes = operand.range != ListRange::Whole
        && stages.iter().any(|stage| match stage {
            FuseStage::Map { params, body, .. } | FuseStage::Filter { params, body } => {
                stage_effects(params, body, false, ctx).writes_lists()
            }
            FuseStage::FlatMap { .. } => true,
        });
    (!positions_needed && !writes).then_some(ListView { operand, stages })
}

impl ListView<'_> {
    /// Call `each` with every element of the list the body would have built. It is given the block
    /// that goes on to the next element.
    pub(crate) fn run(
        &self,
        builder: &mut FuncBuilder,
        ctx: &mut LowerCtx,
        each: &mut dyn FnMut(Temp, Type, &mut FuncBuilder, &mut LowerCtx, BlockId),
    ) {
        let list_ty = self.operand.list.ty();
        let read_ty = combinator_read_elem_ty(self.operand.list, builder, ctx);
        let list = lower_expr(self.operand.list, builder, ctx);
        let bounds: Vec<Temp> = self.operand.bounds.iter().map(|b| lower_expr(b, builder, ctx)).collect();
        let read_ty = checked_elem_ty(list, &list_ty, read_ty, builder);
        let len = LoopSource::Values(list).len(&list_ty, builder);
        let (start, end) = range_of(self.operand.range, &bounds, len, builder);
        let count = int_op(BinOp::Sub, end, start, builder);
        let zero = builder.const_temp(Const::Int(0, Type::Int32));
        let positions = LoopSource::Counter { start: zero, len: count };
        let counters = vec![None; self.stages.len() + 1];
        emit_index_loop(positions, &Type::Array(Box::new(Type::Int32)), &Type::Int32, builder, ctx, |i, _, b, c| {
            let at = int_op(BinOp::Add, start, i, b);
            let value = read_element(list, &list_ty, &read_ty, at, b);
            let next = b.alloc_block("view_next");
            let idx = narrow_loop_index(i, b);
            fm_process(&self.stages, value, read_ty.clone(), idx, &counters, 0, next, &mut |value, value_ty, _, b, c| {
                each(value, value_ty, b, c, next)
            }, b, c);
            if !b.is_current_block_terminated() {
                b.terminate(Terminator::Jump(next));
            }
            b.switch_to(next);
        });
    }
}

/// The positions `[start, end)` that `take`, `drop` or `slice` copy from a list of `len` elements.
fn range_of(range: ListRange, bounds: &[Temp], len: Temp, builder: &mut FuncBuilder) -> (Temp, Temp) {
    let zero = builder.const_temp(Const::Int(0, Type::Int64));
    let bounds: Vec<Temp> = bounds
        .iter()
        .map(|&bound| {
            let wide = builder.alloc_temp(Type::Int64);
            builder.emit(Instruction::Coerce { dst: wide, src: bound, from_ty: Type::Int32, to_ty: Type::Int64 });
            wide
        })
        .collect();
    let clamp = |v: Temp, low: Temp, builder: &mut FuncBuilder| {
        let v = pick(BinOp::Lt, v, low, low, v, builder);
        pick(BinOp::Lt, len, v, len, v, builder)
    };
    let from_end = |v: Temp, builder: &mut FuncBuilder| {
        let counted = int_op(BinOp::Add, len, v, builder);
        pick(BinOp::Lt, v, zero, counted, v, builder)
    };
    match range {
        ListRange::Take => (zero, clamp(bounds[0], zero, builder)),
        ListRange::Drop => (clamp(bounds[0], zero, builder), len),
        ListRange::Slice => {
            let start = from_end(bounds[0], builder);
            let start = clamp(start, zero, builder);
            let end = match bounds.get(1) {
                Some(&end) => {
                    let end = from_end(end, builder);
                    clamp(end, start, builder)
                }
                None => len,
            };
            (start, end)
        }
        ListRange::Whole | ListRange::Absent => (zero, len),
    }
}

fn int_op(op: BinOp, lhs: Temp, rhs: Temp, builder: &mut FuncBuilder) -> Temp {
    let dst = builder.alloc_temp(Type::Int64);
    builder.emit(Instruction::Binary { dst, op, lhs, rhs, operand_ty: Type::Int64, ty: Type::Int64 });
    dst
}

/// `if lhs <op> rhs then yes else no` over `Int64`s.
fn pick(op: BinOp, lhs: Temp, rhs: Temp, yes: Temp, no: Temp, builder: &mut FuncBuilder) -> Temp {
    let holds = builder.alloc_temp(Type::Bool);
    builder.emit(Instruction::Binary { dst: holds, op, lhs, rhs, operand_ty: Type::Int64, ty: Type::Bool });
    let taken = builder.alloc_block("pick_yes");
    let join = builder.alloc_block("pick_join");
    let other = builder.current_block;
    builder.terminate(Terminator::CondJump { cond: holds, then_block: taken, else_block: join });
    builder.switch_to(taken);
    builder.terminate(Terminator::Jump(join));
    builder.switch_to(join);
    let dst = builder.alloc_temp(Type::Int64);
    builder.emit(Instruction::Phi { dst, ty: Type::Int64, incomings: vec![(yes, taken), (no, other)] });
    dst
}

pub(crate) struct Operand<'a> {
    pub(crate) list: &'a TypedExpr,
    pub(crate) range: ListRange,
    pub(crate) bounds: &'a [TypedExpr],
}

/// Lower `expr` when it is a chain this module builds in one go.
pub(crate) fn lower_joined_ranges(expr: &TypedExpr, builder: &mut FuncBuilder, ctx: &mut LowerCtx) -> Option<Temp> {
    let ty = expr.ty();
    let Type::Array(elem) = &ty else { return None };
    let (inner, reversed) = match call_of(peel_widening(expr), builder, ctx) {
        Some(("reverse", [list])) => (peel_widening(list), true),
        _ => (peel_widening(expr), false),
    };
    let (first, second) = match concat_of(inner, builder, ctx) {
        Some((a, b)) => (operand(a, &ty, builder, ctx)?, Some(operand(b, &ty, builder, ctx)?)),
        None => (operand(inner, &ty, builder, ctx)?, None),
    };
    // One range alone is built here for any list, so that it may cut its source down in place; a plain
    // first operand is left to `concat`, which extends it in place when it may.
    let single = second.is_none() && !reversed;
    if first.range == ListRange::Whole && (single || !(reversed && second.is_some())) {
        return None;
    }
    if !single && !(elem.is_flat_scalar() || **elem == Type::Str) {
        return None;
    }
    let later = second.iter().flat_map(|o| std::iter::once(o.list).chain(o.bounds));
    if !first.bounds.iter().chain(later).all(|e| is_pure(e, builder, ctx)) {
        return None;
    }
    let lower = |o: &Operand, builder: &mut FuncBuilder, ctx: &mut LowerCtx| {
        let list = lower_expr(o.list, builder, ctx);
        let mut bounds = o.bounds.iter().map(|b| lower_expr(b, builder, ctx)).collect::<Vec<_>>();
        // `slice` without an end runs to the end of the list.
        let missing = if o.range == ListRange::Slice { i32::MAX } else { 0 };
        while bounds.len() < 2 {
            bounds.push(builder.const_temp(Const::Int(if bounds.is_empty() { 0 } else { missing.into() }, Type::Int32)));
        }
        [list, bounds[0], bounds[1]]
    };
    let mut args = lower(&first, builder, ctx).to_vec();
    match &second {
        Some(second) => args.extend(lower(second, builder, ctx)),
        None => args.extend_from_within(..),
    }
    let intrinsic = Intrinsic::ListJoined {
        first: first.range,
        second: second.map_or(ListRange::Absent, |o| o.range),
        reversed,
    };
    let dst = builder.alloc_temp(ty.clone());
    builder.emit(Instruction::CallIntrinsic { dst, intrinsic, args, ret_ty: ty.clone() });
    Some(dst)
}

/// The expression behind a conversion of a list to the union a parameter declares.
pub(crate) fn peel_widening(expr: &TypedExpr) -> &TypedExpr {
    match expr {
        TypedExpr::Coerce { expr: inner, to, .. } if is_union_ty(to) && matches!(inner.ty(), Type::Array(_)) => {
            peel_widening(inner)
        }
        _ => expr,
    }
}

/// The stdlib list function `expr` calls, with its arguments.
fn call_of<'a>(expr: &'a TypedExpr, builder: &FuncBuilder, ctx: &LowerCtx) -> Option<(&'static str, &'a [TypedExpr])> {
    let TypedExpr::Call { args, partial: false, .. } = expr else { return None };
    Some((combinator_callee_name(expr, builder, ctx)?, args))
}

/// The operands of a `concat` of two lists, whose `AnyVal` result the checker converts to a list.
fn concat_of<'a>(expr: &'a TypedExpr, builder: &FuncBuilder, ctx: &LowerCtx) -> Option<(&'a TypedExpr, &'a TypedExpr)> {
    let TypedExpr::Coerce { expr: call, .. } = expr else { return None };
    match call_of(call, builder, ctx)? {
        ("concat", [a, b]) => Some((a, b)),
        _ => None,
    }
}

pub(crate) fn operand<'a>(expr: &'a TypedExpr, ty: &Type, builder: &FuncBuilder, ctx: &LowerCtx) -> Option<Operand<'a>> {
    let expr = peel_widening(expr);
    let (list, range, bounds) = match call_of(expr, builder, ctx) {
        Some(("take", [list, n @ ..])) if n.len() == 1 => (list, ListRange::Take, n),
        Some(("drop", [list, n @ ..])) if n.len() == 1 => (list, ListRange::Drop, n),
        Some(("slice", [list, bounds @ ..])) if (1..=2).contains(&bounds.len()) => (list, ListRange::Slice, bounds),
        _ => (expr, ListRange::Whole, &[][..]),
    };
    let list = peel_widening(list);
    (list.ty() == *ty && bounds.iter().all(|b| b.ty() == Type::Int32)).then_some(Operand { list, range, bounds })
}

/// Whether evaluating `expr` only reads: no call but `length`, so no write and no fault the order of
/// the copies could be seen through.
fn is_pure(expr: &TypedExpr, builder: &FuncBuilder, ctx: &LowerCtx) -> bool {
    match expr {
        TypedExpr::LocalGet { .. } | TypedExpr::IntLit(..) => true,
        TypedExpr::BinaryOp { left, right, .. } => is_pure(left, builder, ctx) && is_pure(right, builder, ctx),
        TypedExpr::UnaryOp { operand, .. } => is_pure(operand, builder, ctx),
        TypedExpr::Coerce { expr, .. } => is_pure(expr, builder, ctx),
        TypedExpr::Call { func, args, .. } => {
            crate::lower::slice_view::callee_name(func, builder, ctx).is_some_and(|name| name == "length")
                && args.iter().all(|a| is_pure(a, builder, ctx))
        }
        _ => false,
    }
}
