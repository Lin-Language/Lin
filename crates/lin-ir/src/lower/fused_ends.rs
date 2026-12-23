//! Endings that close a `map`/`filter` chain's loop instead of taking a built list: `sum`,
//! `product`, `length`, `min` and `max` fold every element; `some`, `every`, `find` and `while`
//! also leave the loop at the first element that decides them.

use super::*;

/// A `std/array` fold of one list, emitted as the chain's last step.
pub(crate) fn lower_fused_fold(
    sym: &str,
    args: &[TypedExpr],
    result_type: &Type,
    builder: &mut FuncBuilder,
    ctx: &mut LowerCtx,
) -> Option<Temp> {
    let export = sym.split('$').next()?;
    if ctx.replaced_syms.contains(export) {
        return None;
    }
    let [list] = args else { return None };
    let Type::Array(elem) = list.ty() else { return None };
    match export {
        "std_array_sum" => fold_by_reduce(list, &elem, BinOp::Add, 0, true, result_type, builder, ctx),
        "std_array_product" => fold_by_reduce(list, &elem, BinOp::Mul, 1, true, result_type, builder, ctx),
        "std_array_length" | "std_iter_length" => fold_by_reduce(list, &elem, BinOp::Add, 0, false, result_type, builder, ctx),
        "std_array_min" => fold_extreme(list, &elem, BinOp::Lt, result_type, builder, ctx),
        "std_array_max" => fold_extreme(list, &elem, BinOp::Gt, result_type, builder, ctx),
        _ => None,
    }
}

/// `reduce` from `unit` with `acc op elem`, or `acc op 1` when the elements are only counted.
#[allow(clippy::too_many_arguments)]
fn fold_by_reduce(
    list: &TypedExpr,
    elem_ty: &Type,
    op: BinOp,
    unit: i64,
    of_elements: bool,
    result_type: &Type,
    builder: &mut FuncBuilder,
    ctx: &mut LowerCtx,
) -> Option<Temp> {
    FlatElemKind::from_type(result_type)?;
    if of_elements && elem_ty != result_type {
        return None;
    }
    // A fused `flatMap` that builds its inner lists is slower than the plain one followed by the fold.
    let (_, stages) = extract_fuse_chain(list, &Effects::default(), builder, ctx);
    if stages.is_empty() || !splices_every_flatmap(&stages) {
        return None;
    }
    let span = list.span();
    let param = |ty: &Type, ctx: &mut LowerCtx| TypedParam {
        slot: ctx.fresh_slot(),
        name: String::new(),
        ty: ty.clone(),
        default: None,
    };
    let params = [param(result_type, ctx), param(elem_ty, ctx)];
    let read = |p: &TypedParam| Box::new(TypedExpr::LocalGet { slot: p.slot, ty: p.ty.clone(), span });
    let number = |n: i64| {
        if matches!(result_type, Type::Float32 | Type::Float64) {
            TypedExpr::FloatLit(n as f64, result_type.clone(), span)
        } else {
            TypedExpr::IntLit(n, result_type.clone(), span)
        }
    };
    let step = TypedExpr::BinaryOp {
        left: read(&params[0]),
        op,
        right: if of_elements { read(&params[1]) } else { Box::new(number(1)) },
        result_type: result_type.clone(),
        span,
    };
    let fold = TypedExpr::Function {
        name: None,
        params: params.to_vec(),
        body: Box::new(step),
        ret_type: result_type.clone(),
        captures: Vec::new(),
        span,
        lambda_id: 0,
    };
    Some(lower_intrinsic_call("lin_reduce", &[list.clone(), number(unit), fold], result_type, builder, ctx))
}

/// `min`/`max` as `std/array` defines them: the first element, then each later one that compares
/// `op` against the best so far. An empty chain fails as reading element 0 of an empty list does.
fn fold_extreme(
    list: &TypedExpr,
    elem_ty: &Type,
    op: BinOp,
    result_type: &Type,
    builder: &mut FuncBuilder,
    ctx: &mut LowerCtx,
) -> Option<Temp> {
    FlatElemKind::from_type(result_type)?;
    if elem_ty != result_type || matches!(result_type, Type::Bool) {
        return None;
    }
    let (base, stages) = extract_fuse_chain(list, &Effects::default(), builder, ctx);
    if stages.is_empty() || !splices_every_flatmap(&stages) {
        return None;
    }
    let base_ty = base.ty();
    let read_elem_ty = combinator_read_elem_ty(base, builder, ctx);
    let source = LoopSource::lower(base, builder, ctx);
    let zero = if matches!(result_type, Type::Float32 | Type::Float64) {
        Const::Float(0.0, result_type.clone())
    } else {
        Const::Int(0, result_type.clone())
    };
    let zero = builder.const_temp(zero);
    let unseen = builder.const_temp(Const::Bool(false));
    let best = builder.alloc_temp(Type::TypeVar(u32::MAX));
    builder.emit(Instruction::MakeCell { dst: best, init: zero, ty: result_type.clone(), stack: true });
    let seen = builder.alloc_temp(Type::TypeVar(u32::MAX));
    builder.emit(Instruction::MakeCell { dst: seen, init: unseen, ty: Type::Bool, stack: true });

    let counters = fm_alloc_counters(&stages, 1, builder);
    emit_chain_loop(source, &base_ty, &read_elem_ty, &stages, &counters, builder, ctx, &mut |val, val_ty, _, b, _| {
        let val = coerce_arg_to_param_repr(val, &val_ty, result_type, b);
        let had = b.alloc_temp(Type::Bool);
        b.emit(Instruction::CellGet { dst: had, cell: seen, ty: Type::Bool });
        let compare = b.alloc_block("extreme_compare");
        let take = b.alloc_block("extreme_take");
        let done = b.alloc_block("extreme_done");
        b.terminate(Terminator::CondJump { cond: had, then_block: compare, else_block: take });
        b.switch_to(compare);
        let so_far = b.alloc_temp(result_type.clone());
        b.emit(Instruction::CellGet { dst: so_far, cell: best, ty: result_type.clone() });
        let better = b.alloc_temp(Type::Bool);
        b.emit(Instruction::Binary { dst: better, op, lhs: val, rhs: so_far, operand_ty: result_type.clone(), ty: Type::Bool });
        b.terminate(Terminator::CondJump { cond: better, then_block: take, else_block: done });
        b.switch_to(take);
        b.emit(Instruction::CellSet { cell: best, value: val, ty: result_type.clone() });
        let yes = b.const_temp(Const::Bool(true));
        b.emit(Instruction::CellSet { cell: seen, value: yes, ty: Type::Bool });
        b.terminate(Terminator::Jump(done));
        b.switch_to(done);
    });
    fm_free_counters(&counters, builder);

    let had = builder.alloc_temp(Type::Bool);
    builder.emit(Instruction::CellGet { dst: had, cell: seen, ty: Type::Bool });
    let empty = builder.alloc_block("extreme_empty");
    let done = builder.alloc_block("extreme_result");
    builder.terminate(Terminator::CondJump { cond: had, then_block: done, else_block: empty });
    builder.switch_to(empty);
    let span = list.span();
    let none = TypedExpr::MakeArray { elements: Vec::new(), spreads: Vec::new(), ty: list.ty(), span };
    let first = TypedExpr::Index {
        object: Box::new(none),
        key: Box::new(TypedExpr::IntLit(0, Type::Int32, span)),
        result_type: result_type.clone(),
        span,
    };
    lower_expr(&first, builder, ctx);
    builder.terminate(Terminator::Jump(done));
    builder.switch_to(done);
    let result = builder.alloc_temp(result_type.clone());
    builder.emit(Instruction::CellGet { dst: result, cell: best, ty: result_type.clone() });
    builder.emit(Instruction::FreeCell { cell: best, ty: result_type.clone(), stack: true });
    builder.emit(Instruction::FreeCell { cell: seen, ty: Type::Bool, stack: true });
    Some(result)
}

#[derive(Clone, Copy, PartialEq)]
pub(crate) enum Search {
    Some,
    Every,
    Find,
    While,
}

/// A search ending over a chain whose stage callbacks can all be skipped: they have no effects
/// and cannot fail, so running them only up to the deciding element shows nowhere.
pub(crate) fn lower_fused_search(
    search: Search,
    args: &[TypedExpr],
    result_type: &Type,
    builder: &mut FuncBuilder,
    ctx: &mut LowerCtx,
) -> Option<Temp> {
    let [list, predicate] = args else { return None };
    let (params, body) = inlinable_local_fn(predicate, builder, ctx)?;
    let (params, body) = (params.to_vec(), body.clone());
    let terminal = terminal_effects(predicate, &[], builder, ctx);
    let (base, stages) = extract_fuse_chain(list, &terminal, builder, ctx);
    let skippable = |stage: &FuseStage| {
        let (params, body, is_flat_map) = match stage {
            FuseStage::Map { params, body, .. } | FuseStage::Filter { params, body } => (params, body, false),
            FuseStage::FlatMap { params, body, .. } => (params, body, true),
        };
        !stage_effects(params, body, is_flat_map, ctx).has_side_effects() && !may_fail(body)
    };
    if stages.is_empty() || !splices_every_flatmap(&stages) || !stages.iter().all(skippable) {
        return None;
    }

    let base_ty = base.ty();
    let mut read_elem_ty = combinator_read_elem_ty(base, builder, ctx);
    let source = LoopSource::lower(base, builder, ctx);
    if let LoopSource::Values(values) = source {
        read_elem_ty = checked_elem_ty(values, &base_ty, read_elem_ty, builder);
    }
    let counters = fm_alloc_counters(&stages, if takes_index(&params, 1, &body) { 2 } else { 1 }, builder);
    let carry = if search == Search::Find { find_carry_ty(result_type) } else { Type::Bool };
    let mut incomings: Vec<(Temp, BlockId)> = Vec::new();
    emit_chain_loop(source, &base_ty, &read_elem_ty, &stages, &counters, builder, ctx, &mut |value, value_ty, idx, b, c| {
        let (raw, raw_ty) = inline_lambda_body(&params, &body, &[(value, value_ty.clone()), (idx, Type::Int32)], b, c);
        let holds = if matches!(raw_ty, Type::Bool) {
            raw
        } else {
            let d = b.alloc_temp(Type::Bool);
            b.emit(Instruction::Coerce { dst: d, src: raw, from_ty: raw_ty, to_ty: Type::Bool });
            d
        };
        let hit = b.alloc_block("search_hit");
        let on = b.alloc_block("search_on");
        // `every` and `while` are decided by the first element the predicate rejects.
        let (then_block, else_block) =
            if matches!(search, Search::Every | Search::While) { (on, hit) } else { (hit, on) };
        b.terminate(Terminator::CondJump { cond: holds, then_block, else_block });
        b.switch_to(hit);
        let result = if search == Search::Find {
            find_carry_elem(value, &value_ty, &carry, b)
        } else {
            b.const_temp(Const::Bool(search == Search::Some))
        };
        // Left open until the exit block, which follows every block defining a result.
        incomings.push((result, b.current_block));
        b.switch_to(on);
    });
    let on_miss = if search == Search::Find {
        let null = builder.const_temp(Const::Null);
        find_carry_null(null, &carry, builder)
    } else {
        builder.const_temp(Const::Bool(search == Search::Every))
    };
    incomings.push((on_miss, builder.current_block));

    let exit = builder.alloc_block("search_exit");
    for &(_, end) in &incomings {
        builder.switch_to(end);
        builder.terminate(Terminator::Jump(exit));
    }
    builder.switch_to(exit);
    let result = builder.alloc_temp(carry.clone());
    builder.emit(Instruction::Phi { dst: result, ty: carry.clone(), incomings });
    fm_free_counters(&counters, builder);
    Some(match search {
        Search::While => builder.const_temp(Const::Null),
        // The caller owns the kept element as the declared type, not as the box that carried it.
        Search::Find if carry != *result_type && !matches!(result_type, Type::TypeVar(_)) => {
            let dst = builder.alloc_temp(result_type.clone());
            builder.emit(Instruction::Coerce { dst, src: result, from_ty: carry, to_ty: result_type.clone() });
            dst
        }
        _ => result,
    })
}
