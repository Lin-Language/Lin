//! `map` over the windows of `sliding` or the pieces of `chunk` of a number list, when the callback
//! only reads the window it is given: one buffer is refilled for every window.

use super::*;

/// A `map` this lowers by refilling one window.
pub(crate) struct Windowed<'a> {
    list: &'a TypedExpr,
    size: &'a TypedExpr,
    overlapping: bool,
    params: Vec<TypedParam>,
    body: TypedExpr,
}

/// Whether `map(windows, callback)` qualifies: see the module comment.
pub(crate) fn match_windowed_map<'a>(
    windows: &'a TypedExpr,
    callback: &TypedExpr,
    builder: &FuncBuilder,
    ctx: &LowerCtx,
) -> Option<Windowed<'a>> {
    let TypedExpr::Call { func, args, .. } = windows else { return None };
    let TypedExpr::LocalGet { slot, .. } = func.as_ref() else { return None };
    let overlapping = match ctx.combinator_spec_slots.get(slot) {
        Some(&"sliding") => true,
        Some(&"chunk") => false,
        _ => return None,
    };
    let [list, size] = args.as_slice() else { return None };
    let list_ty = list.ty();
    let Type::Array(elem) = &list_ty else { return None };
    FlatElemKind::from_type(elem)?;
    let (params, body) = inlinable_local_fn(callback, builder, ctx)?;
    let (params, body) = (params.to_vec(), body.clone());
    let window_param = params.first().filter(|p| p.ty == list_ty)?;
    // The windows are all taken before the callback first runs, so it must not write the list.
    if !only_read(&body, window_param.slot, ctx) || ctx.effects.of_body(&params, &body).writes_lists() {
        return None;
    }
    Some(Windowed { list, size, overlapping, params, body })
}

pub(crate) fn lower_windowed_map(
    args: &[TypedExpr],
    out_elem_ty: &Type,
    result_type: &Type,
    builder: &mut FuncBuilder,
    ctx: &mut LowerCtx,
) -> Option<Temp> {
    let Windowed { list, size, overlapping, params, body } = match_windowed_map(&args[0], &args[1], builder, ctx)?;
    let list_ty = list.ty();
    let elem = iter_elem_type(&list_ty);

    let read_ty = combinator_read_elem_ty(list, builder, ctx);
    let source = lower_expr(list, builder, ctx);
    let read_ty = checked_elem_ty(source, &list_ty, read_ty, builder);
    let size_raw = lower_expr(size, builder, ctx);
    let size32 = coerce_scalar_exact(size_raw, &size.ty(), &Type::Int32, builder);
    let size64 = builder.alloc_temp(Type::Int64);
    builder.emit(Instruction::Coerce { dst: size64, src: size32, from_ty: Type::Int32, to_ty: Type::Int64 });

    let zero = builder.const_temp(Const::Int(0, Type::Int64));
    let one = builder.const_temp(Const::Int(1, Type::Int64));
    let width = choose(BinOp::Lt, size64, one, one, size64, builder);
    let len = emit_iterable_len(source, &list_ty, builder);
    let count = if overlapping {
        let spare = int_op(BinOp::Sub, len, width, builder);
        let count = int_op(BinOp::Add, spare, one, builder);
        choose(BinOp::Lt, count, zero, zero, count, builder)
    } else {
        let below = int_op(BinOp::Sub, width, one, builder);
        let rounded = int_op(BinOp::Add, len, below, builder);
        int_op(BinOp::Div, rounded, width, builder)
    };
    let capacity = choose(BinOp::Lt, width, len, width, len, builder);
    let (out, flat) = alloc_output_array_with_capacity(out_elem_ty, result_type, Some(count), builder);
    let (window, window_flat) = alloc_output_array_with_capacity(&elem, &list_ty, Some(capacity), builder);

    let start = builder.const_temp(Const::Int(0, Type::Int32));
    let windows = LoopSource::Counter { start, len: count };
    emit_index_loop_with_len(windows, &list_ty, &Type::Int32, count, builder, ctx, |i, _, b, c| {
        let from = if overlapping { i } else { int_op(BinOp::Mul, i, width, b) };
        let rest = int_op(BinOp::Sub, len, from, b);
        let held = choose(BinOp::Lt, rest, width, rest, width, b);
        let items = LoopSource::Counter { start, len: held };
        emit_index_loop_with_len(items, &list_ty, &Type::Int32, held, b, c, |j, _, b, _| {
            let at = int_op(BinOp::Add, from, j, b);
            let value = read_element(source, &list_ty, &read_ty, at, b);
            store_output(window, window_flat, &elem, j, value, &read_ty, b);
        });
        finish_output(window, window_flat, held, b);
        let idx = narrow_loop_index(i, b);
        let (mapped, mapped_ty) =
            inline_lambda_body(&params, &body, &[(window, list_ty.clone()), (idx, Type::Int32)], b, c);
        store_output(out, flat, out_elem_ty, i, mapped, &mapped_ty, b);
    });
    finish_output(out, flat, count, builder);
    Some(out)
}

/// Whether `body` only takes elements or a total from the list bound to `slot`: it cannot keep the
/// list, pass it on or change it.
fn only_read(body: &TypedExpr, slot: usize, ctx: &LowerCtx) -> bool {
    let is_list = |e: &TypedExpr| {
        let e = match e {
            TypedExpr::Coerce { expr, .. } => expr,
            other => other,
        };
        matches!(e, TypedExpr::LocalGet { slot: s, .. } if *s == slot)
    };
    match body {
        TypedExpr::LocalGet { slot: s, .. } => *s != slot,
        TypedExpr::LocalSet { slot: s, value, .. } => *s != slot && only_read(value, slot, ctx),
        TypedExpr::Function { captures, .. } => captures.iter().all(|c| c.outer_slot != slot),
        TypedExpr::Index { object, key, .. } if is_list(object) => only_read(key, slot, ctx),
        TypedExpr::Call { func, args, .. }
            if matches!(args.as_slice(), [list] if is_list(list))
                && matches!(func.as_ref(), TypedExpr::LocalGet { slot: f, .. }
                    if ctx.import_fn_slots.get(f).is_some_and(|(sym, _)| {
                        matches!(sym.split('$').next(), Some("std_array_sum" | "std_array_product" | "std_array_length"))
                    })) =>
        {
            true
        }
        _ => {
            let mut read = true;
            crate::monomorphize::for_each_child(body, &mut |child| read &= only_read(child, slot, ctx));
            read
        }
    }
}

fn int_op(op: BinOp, lhs: Temp, rhs: Temp, builder: &mut FuncBuilder) -> Temp {
    let dst = builder.alloc_temp(Type::Int64);
    builder.emit(Instruction::Binary { dst, op, lhs, rhs, operand_ty: Type::Int64, ty: Type::Int64 });
    dst
}

/// `if lhs op rhs then then_value else else_value`, over `Int64`s.
pub(crate) fn choose(op: BinOp, lhs: Temp, rhs: Temp, then_value: Temp, else_value: Temp, builder: &mut FuncBuilder) -> Temp {
    let test = builder.alloc_temp(Type::Bool);
    builder.emit(Instruction::Binary { dst: test, op, lhs, rhs, operand_ty: Type::Int64, ty: Type::Bool });
    let then_block = builder.alloc_block("choose_then");
    let else_block = builder.alloc_block("choose_else");
    let merge = builder.alloc_block("choose_merge");
    builder.terminate(Terminator::CondJump { cond: test, then_block, else_block });
    builder.switch_to(then_block);
    builder.terminate(Terminator::Jump(merge));
    builder.switch_to(else_block);
    builder.terminate(Terminator::Jump(merge));
    builder.switch_to(merge);
    let dst = builder.alloc_temp(Type::Int64);
    builder.emit(Instruction::Phi {
        dst, ty: Type::Int64, incomings: vec![(then_value, then_block), (else_value, else_block)],
    });
    dst
}
