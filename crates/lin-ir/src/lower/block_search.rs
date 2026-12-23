//! Skipping, a block at a time, the leading elements of a number list that do not decide a search.

use super::*;

/// The elements tested together.
const BLOCK: i64 = 64;

/// The largest predicate worth emitting a second time.
const MAX_PREDICATE_NODES: usize = 32;

/// Emit a loop over whole blocks of a packed number list which leaves at the first block holding an
/// element that decides the search, and return the index that block starts at: the search's own loop
/// starts there. A search given a start index reads below `len` only, and its predicate cannot shorten
/// the list, so it may read with [`read_in_bounds`]. The predicate runs on the whole block, with no exit inside it for the vectoriser to
/// stop at, so it must have no effects and no way to fault. `decides` is the value of the predicate
/// that ends the search.
#[allow(clippy::too_many_arguments)]
pub(crate) fn skip_undecided_blocks(
    source: LoopSource,
    list_ty: &Type,
    elem_ty: &Type,
    len: Temp,
    params: &[TypedParam],
    body: &TypedExpr,
    decides: bool,
    builder: &mut FuncBuilder,
    ctx: &mut LowerCtx,
) -> Option<Temp> {
    let LoopSource::Values(list) = source else { return None };
    let Type::Array(elem) = list_ty else { return None };
    FlatElemKind::from_type(elem)?;
    if **elem != *elem_ty || builder.checked_read_temps.contains(&list) {
        return None;
    }
    if node_count(body).is_none_or(|n| n > MAX_PREDICATE_NODES)
        || may_fail(body)
        || ctx.effects.of_body(params, body).has_side_effects()
    {
        return None;
    }

    let zero = builder.const_temp(Const::Int(0, Type::Int64));
    Some(skip_blocks(list, list_ty, elem_ty, zero, len, builder, |value, at, builder| {
        let idx = narrow_loop_index(at, builder);
        let (raw, raw_ty) = inline_lambda_body(params, body, &[(value, elem_ty.clone()), (idx, Type::Int32)], builder, ctx);
        let mut holds = raw;
        if !matches!(raw_ty, Type::Bool) {
            holds = builder.alloc_temp(Type::Bool);
            builder.emit(Instruction::Coerce { dst: holds, src: raw, from_ty: raw_ty, to_ty: Type::Bool });
        }
        if !decides {
            let rejected = builder.alloc_temp(Type::Bool);
            builder.emit(Instruction::Unary { dst: rejected, op: UnaryOp::Not, operand: holds, ty: Type::Bool });
            holds = rejected;
        }
        holds
    }))
}

/// The loop over whole blocks of the packed `list` from `from`: it returns the first block start at
/// which `decides` holds for some element, or the first at which a whole block no longer fits.
fn skip_blocks(
    list: Temp,
    list_ty: &Type,
    elem_ty: &Type,
    from: Temp,
    len: Temp,
    builder: &mut FuncBuilder,
    decides: impl FnOnce(Temp, Temp, &mut FuncBuilder) -> Temp,
) -> Temp {
    let zero = builder.const_temp(Const::Int(0, Type::Int64));
    let zero = builder.const_temp(Const::Int(0, Type::Int64));
    let one = builder.const_temp(Const::Int(1, Type::Int64));
    let block = builder.const_temp(Const::Int(BLOCK, Type::Int64));
    let none = builder.const_temp(Const::Bool(false));
    let [start, end, j, j_next] = std::array::from_fn(|_| builder.alloc_temp(Type::Int64));
    let [fits, any, any_next, more] = std::array::from_fn(|_| builder.alloc_temp(Type::Bool));

    let preheader = builder.current_block;
    let header = builder.alloc_block("skip_header");
    let inner = builder.alloc_block("skip_body");
    builder.terminate(Terminator::Jump(header));

    builder.switch_to(header);
    builder.emit(Instruction::Phi { dst: start, ty: Type::Int64, incomings: vec![(from, preheader), (end, header)] });
    builder.emit(Instruction::Binary { dst: end, op: BinOp::Add, lhs: start, rhs: block, operand_ty: Type::Int64, ty: Type::Int64 });
    builder.emit(Instruction::Binary { dst: fits, op: BinOp::LtEq, lhs: end, rhs: len, operand_ty: Type::Int64, ty: Type::Bool });

    builder.switch_to(inner);
    builder.emit(Instruction::Phi { dst: j, ty: Type::Int64, incomings: vec![(zero, header), (j_next, inner)] });
    builder.emit(Instruction::Phi { dst: any, ty: Type::Bool, incomings: vec![(none, header), (any_next, inner)] });
    let at = builder.alloc_temp(Type::Int64);
    builder.emit(Instruction::Binary { dst: at, op: BinOp::Add, lhs: start, rhs: j, operand_ty: Type::Int64, ty: Type::Int64 });
    let value = read_in_bounds(list, list_ty, elem_ty, at, builder);
    let holds = decides(value, at, builder);
    builder.emit(Instruction::Binary { dst: any_next, op: BinOp::Or, lhs: any, rhs: holds, operand_ty: Type::Bool, ty: Type::Bool });
    builder.emit(Instruction::Binary { dst: j_next, op: BinOp::Add, lhs: j, rhs: one, operand_ty: Type::Int64, ty: Type::Int64 });
    builder.emit(Instruction::Binary { dst: more, op: BinOp::Lt, lhs: j_next, rhs: block, operand_ty: Type::Int64, ty: Type::Bool });
    let back = builder.current_block;
    // Allocated after the predicate's own blocks, which define what they read.
    let tested = builder.alloc_block("skip_tested");
    let advance = builder.alloc_block("skip_advance");
    let done = builder.alloc_block("skip_done");
    builder.terminate(Terminator::CondJump { cond: more, then_block: inner, else_block: tested });
    builder.patch_phi_incoming(inner, j, inner, back);
    builder.patch_phi_incoming(inner, any, inner, back);

    builder.switch_to(header);
    builder.terminate(Terminator::CondJump { cond: fits, then_block: inner, else_block: done });
    builder.patch_phi_incoming(header, start, header, advance);

    builder.switch_to(tested);
    builder.terminate(Terminator::CondJump { cond: any_next, then_block: done, else_block: advance });
    builder.switch_to(advance);
    builder.terminate(Terminator::Jump(header));

    builder.switch_to(done);
    start
}

/// `indexOf` of a number in a list of them: over a packed list, skip whole blocks without the value
/// and then look through the rest. A list of numbers stored tagged goes to the function itself.
pub(crate) fn lower_index_of(
    args: &[TypedExpr],
    function: FuncId,
    builder: &mut FuncBuilder,
    ctx: &mut LowerCtx,
) -> Option<Temp> {
    let (list, target, from) = match args {
        [list, target] => (list, target, None),
        [list, target, from] => (list, target, Some(from)),
        _ => return None,
    };
    let list_ty = list.ty();
    let Type::Array(elem) = &list_ty else { return None };
    let kind = FlatElemKind::from_type(elem)?;
    if target.ty() != **elem || from.is_some_and(|f| f.ty() != Type::Int32) {
        return None;
    }
    let elem_ty = (**elem).clone();
    let list = lower_expr(list, builder, ctx);
    let target = lower_expr(target, builder, ctx);
    let from = match from {
        Some(from) => lower_expr(from, builder, ctx),
        None => builder.const_temp(Const::Int(0, Type::Int32)),
    };

    let packed = builder.alloc_temp(Type::Bool);
    builder.emit(Instruction::CallIntrinsic {
        dst: packed, intrinsic: Intrinsic::FlatArrayIsPacked(kind), args: vec![list], ret_ty: Type::Bool,
    });
    let [search, tagged, done] = ["index_packed", "index_tagged", "index_done"].map(|name| builder.alloc_block(name));
    builder.terminate(Terminator::CondJump { cond: packed, then_block: search, else_block: tagged });

    builder.switch_to(tagged);
    let called = builder.alloc_temp(Type::Int32);
    builder.emit(Instruction::Call {
        dst: called, callee: CallTarget::Direct(function), args: vec![list, target, from], ret_ty: Type::Int32,
    });
    builder.terminate(Terminator::Jump(done));

    builder.switch_to(search);
    let len = LoopSource::Values(list).len(&list_ty, builder);
    let zero = builder.const_temp(Const::Int(0, Type::Int64));
    let one = builder.const_temp(Const::Int(1, Type::Int64));
    let none = builder.const_temp(Const::Int(-1, Type::Int32));
    let [wide, back, start] = std::array::from_fn(|_| builder.alloc_temp(Type::Int64));
    builder.emit(Instruction::Coerce { dst: wide, src: from, from_ty: Type::Int32, to_ty: Type::Int64 });
    // A negative start counts back from the end, and one before the list searches all of it.
    builder.emit(Instruction::Binary { dst: back, op: BinOp::Add, lhs: len, rhs: wide, operand_ty: Type::Int64, ty: Type::Int64 });
    let counted = choose(BinOp::Lt, wide, zero, back, wide, builder);
    let first = choose(BinOp::Lt, counted, zero, zero, counted, builder);
    let skipped = skip_blocks(list, &list_ty, &elem_ty, first, len, builder, |value, _, builder| {
        equals(value, target, &elem_ty, builder)
    });

    let preheader = builder.current_block;
    let [header, read, next, found] = ["index_header", "index_read", "index_next", "index_found"]
        .map(|name| builder.alloc_block(name));
    builder.terminate(Terminator::Jump(header));
    builder.switch_to(header);
    let at = start;
    let after = builder.alloc_temp(Type::Int64);
    builder.emit(Instruction::Phi { dst: at, ty: Type::Int64, incomings: vec![(skipped, preheader), (after, next)] });
    let more = builder.alloc_temp(Type::Bool);
    builder.emit(Instruction::Binary { dst: more, op: BinOp::Lt, lhs: at, rhs: len, operand_ty: Type::Int64, ty: Type::Bool });
    builder.terminate(Terminator::CondJump { cond: more, then_block: read, else_block: done });
    builder.switch_to(read);
    let value = read_in_bounds(list, &list_ty, &elem_ty, at, builder);
    let same = equals(value, target, &elem_ty, builder);
    builder.terminate(Terminator::CondJump { cond: same, then_block: found, else_block: next });
    builder.switch_to(next);
    builder.emit(Instruction::Binary { dst: after, op: BinOp::Add, lhs: at, rhs: one, operand_ty: Type::Int64, ty: Type::Int64 });
    builder.terminate(Terminator::Jump(header));
    builder.switch_to(found);
    let index = narrow_loop_index(at, builder);
    builder.terminate(Terminator::Jump(done));

    builder.switch_to(done);
    let result = builder.alloc_temp(Type::Int32);
    builder.emit(Instruction::Phi {
        dst: result, ty: Type::Int32, incomings: vec![(called, tagged), (none, header), (index, found)],
    });
    Some(result)
}

fn equals(value: Temp, target: Temp, elem_ty: &Type, builder: &mut FuncBuilder) -> Temp {
    let same = builder.alloc_temp(Type::Bool);
    builder.emit(Instruction::Binary { dst: same, op: BinOp::Eq, lhs: value, rhs: target, operand_ty: elem_ty.clone(), ty: Type::Bool });
    same
}

/// `list[i]` where `0 <= i < length(list)` is known.
pub(crate) fn read_in_bounds(list: Temp, list_ty: &Type, elem_ty: &Type, i: Temp, builder: &mut FuncBuilder) -> Temp {
    let value = builder.alloc_temp(elem_ty.clone());
    builder.emit(Instruction::Index {
        dst: value, object: list, key: i, obj_ty: list_ty.clone(), key_ty: Type::Int64,
        result_ty: elem_ty.clone(), nonneg: true, proven_inbounds: true,
    });
    value
}
