//! `minBy` and `maxBy` over a packed record list, when the key function only reads the record's
//! fields. The loop reads each record where it is and remembers the winner's position, so that only
//! the record returned takes a reference. A key function that could write a record, or move one in a
//! list, goes to the stdlib function, which holds on to the winner itself.

use super::*;
use crate::lower::combinator::{checked_elem_ty, combinator_read_elem_ty, inline_lambda_body_packed_view};

pub(crate) fn lower_arg_by(
    name: &str,
    args: &[TypedExpr],
    result_type: &Type,
    builder: &mut FuncBuilder,
    ctx: &mut LowerCtx,
) -> Option<Temp> {
    let op = match name {
        "minBy" => BinOp::Lt,
        "maxBy" => BinOp::Gt,
        _ => return None,
    };
    let [list, key_fn] = args else { return None };
    let list_ty = list.ty();
    if !is_sealed_scalar_array(&list_ty) {
        return None;
    }
    let (params, body) = inlinable_local_fn(key_fn, builder, ctx)?;
    let (params, body) = (params.to_vec(), body.clone());
    let key_ty = body.ty();
    let [param] = params.as_slice() else { return None };
    if !key_ty.is_numeric()
        || !elem_view_eligible(param.slot, &body, ctx)
        || ctx.effects.of_body(&params, &body).moves_records()
    {
        return None;
    }

    let elem_ty = iter_elem_type(&list_ty);
    let read_ty = combinator_read_elem_ty(list, builder, ctx);
    let list = lower_expr(list, builder, ctx);
    let read_ty = checked_elem_ty(list, &list_ty, read_ty, builder);
    let zero = builder.const_temp(Const::Int(0, Type::Int64));
    let one = builder.const_temp(Const::Int(1, Type::Int64));
    // Reading the first record faults on an empty list before the key function runs.
    let first = read_element(list, &list_ty, &read_ty, zero, builder);
    let key_of = |i: Temp, builder: &mut FuncBuilder, ctx: &mut LowerCtx| {
        let idx = narrow_loop_index(i, builder);
        let (raw, raw_ty) =
            inline_lambda_body_packed_view(&params, &body, list, i, &elem_ty, idx, builder, ctx);
        coerce_arg_to_param_repr(raw, &raw_ty, &key_ty, builder)
    };
    let first_key = {
        let (raw, raw_ty) =
            inline_lambda_body(&params, &body, &[(first, read_ty.clone())], builder, ctx);
        coerce_arg_to_param_repr(raw, &raw_ty, &key_ty, builder)
    };
    let len = emit_iterable_len(list, &list_ty, builder);

    let preheader = builder.current_block;
    let header = builder.alloc_block("argby_header");
    let body_block = builder.alloc_block("argby_body");
    let take = builder.alloc_block("argby_take");
    let latch = builder.alloc_block("argby_latch");
    let exit = builder.alloc_block("argby_exit");
    let [i, i_next, best, best_next] = [(); 4].map(|_| builder.alloc_temp(Type::Int64));
    let [best_key, best_key_next] = [(); 2].map(|_| builder.alloc_temp(key_ty.clone()));
    builder.terminate(Terminator::Jump(header));

    // The phis of the header name the latch, which is known before it is filled.
    builder.switch_to(header);
    builder.emit(Instruction::Phi { dst: i, ty: Type::Int64, incomings: vec![(one, preheader), (i_next, latch)] });
    builder.emit(Instruction::Phi { dst: best, ty: Type::Int64, incomings: vec![(zero, preheader), (best_next, latch)] });
    builder.emit(Instruction::Phi {
        dst: best_key,
        ty: key_ty.clone(),
        incomings: vec![(first_key, preheader), (best_key_next, latch)],
    });
    let more = builder.alloc_temp(Type::Bool);
    builder.emit(Instruction::Binary { dst: more, op: BinOp::Lt, lhs: i, rhs: len, operand_ty: Type::Int64, ty: Type::Bool });
    builder.terminate(Terminator::CondJump { cond: more, then_block: body_block, else_block: exit });

    builder.switch_to(body_block);
    let key = key_of(i, builder, ctx);
    let wins = builder.alloc_temp(Type::Bool);
    builder.emit(Instruction::Binary { dst: wins, op, lhs: key, rhs: best_key, operand_ty: key_ty.clone(), ty: Type::Bool });
    let compared = builder.current_block;
    builder.terminate(Terminator::CondJump { cond: wins, then_block: take, else_block: latch });
    builder.switch_to(take);
    builder.terminate(Terminator::Jump(latch));

    builder.switch_to(latch);
    builder.emit(Instruction::Phi { dst: best_next, ty: Type::Int64, incomings: vec![(i, take), (best, compared)] });
    builder.emit(Instruction::Phi { dst: best_key_next, ty: key_ty.clone(), incomings: vec![(key, take), (best_key, compared)] });
    builder.emit(Instruction::Binary { dst: i_next, op: BinOp::Add, lhs: i, rhs: one, operand_ty: Type::Int64, ty: Type::Int64 });
    builder.terminate(Terminator::Jump(header));

    builder.switch_to(exit);
    let winner = read_element(list, &list_ty, &read_ty, best, builder);
    Some(coerce_arg_to_param_repr(winner, &read_ty, result_type, builder))
}
