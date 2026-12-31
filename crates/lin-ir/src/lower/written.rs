//! A `flatMap` callback whose list is only appended to the result writes to the result itself:
//! the steps of a `map` or `filter`, and the parts of a literal with spreads.
//!
//! The result is new and no callback can name it, so writing to it early is not observable.

use super::combinator::*;
use super::effects::Effects;
use super::expr::{lower_block_around, lower_expr};
use super::*;

/// Element types whose values are appended as they are read, with no conversion.
fn kept_as_read(elem: &Type) -> bool {
    elem.is_flat_scalar() || matches!(elem, Type::Bool | Type::Str)
}

/// Whether [`write`] takes `body`, a list of `elem`.
pub(super) fn writable(body: &TypedExpr, elem: &Type, builder: &FuncBuilder, ctx: &LowerCtx) -> bool {
    let list = |ty: &Type| matches!(ty, Type::Array(of) if **of == *elem);
    if !kept_as_read(elem) {
        return false;
    }
    match peel_list_coerce(body) {
        literal @ TypedExpr::MakeArray { elements, spreads, ty, .. } => {
            list(ty)
                && !has_return(literal)
                && elements.iter().all(|e| e.ty() == *elem)
                && spreads.iter().all(|(_, spread)| list(&spread.ty()))
        }
        TypedExpr::If { then_br, else_br, .. } => writable(then_br, elem, builder, ctx) && writable(else_br, elem, builder, ctx),
        // Only where the list is the body's value is this reached, and a `return` there is its value.
        TypedExpr::Return { value, .. } => writable(value, elem, builder, ctx),
        // A `return` among the statements is an early one.
        block @ TypedExpr::Block { stmts, expr, .. } => {
            (stmts.is_empty() || !has_return(block)) && writable(expr, elem, builder, ctx)
        }
        call @ TypedExpr::Call { .. } => {
            (calls_std_iter(call, "map", builder, ctx) || calls_std_iter(call, "filter", builder, ctx))
                && list(&call.ty())
                && !extract_fuse_chain(call, &Effects::default(), builder, ctx).1.is_empty()
        }
        _ => false,
    }
}

/// Append the elements of `body`, which [`writable`] accepts, to `out`.
pub(super) fn write(body: &TypedExpr, out: Temp, elem: &Type, builder: &mut FuncBuilder, ctx: &mut LowerCtx) {
    let flat = FlatElemKind::from_type(elem);
    match peel_list_coerce(body) {
        TypedExpr::MakeArray { elements, spreads, .. } => {
            // As where the list is built: every element, then every spread list, then the copying.
            let values: Vec<(Temp, Type)> = elements.iter().map(|e| (lower_expr(e, builder, ctx), e.ty())).collect();
            let lists: Vec<(usize, Temp, &TypedExpr)> =
                spreads.iter().map(|(at, list)| (*at, lower_expr(list, builder, ctx), list)).collect();
            let mut lists = lists.into_iter().peekable();
            for at in 0..=values.len() {
                while let Some((_, list, source)) = lists.next_if(|(before, ..)| *before <= at) {
                    write_list(list, source, out, elem, builder, ctx);
                }
                if let Some((value, ty)) = values.get(at) {
                    push_output(out, flat, elem, *value, ty, builder);
                }
            }
        }
        TypedExpr::If { cond, then_br, else_br, .. } => {
            let raw = lower_expr(cond, builder, ctx);
            let raw_ty = builder.temp_types.get(&raw).cloned().unwrap_or_else(|| cond.ty());
            let holds = if matches!(raw_ty, Type::Bool) {
                raw
            } else {
                let dst = builder.alloc_temp(Type::Bool);
                builder.emit(Instruction::Coerce { dst, src: raw, from_ty: raw_ty, to_ty: Type::Bool });
                dst
            };
            let then_block = builder.alloc_block("written_then");
            let else_block = builder.alloc_block("written_else");
            let join = builder.alloc_block("written_join");
            builder.terminate(Terminator::CondJump { cond: holds, then_block, else_block });
            for (block, branch) in [(then_block, then_br), (else_block, else_br)] {
                builder.switch_to(block);
                write(branch, out, elem, builder, ctx);
                if !builder.is_current_block_terminated() {
                    builder.terminate(Terminator::Jump(join));
                }
            }
            builder.switch_to(join);
        }
        TypedExpr::Return { value, .. } => write(value, out, elem, builder, ctx),
        TypedExpr::Block { stmts, expr, .. } => {
            lower_block_around(stmts, expr, builder, ctx, |builder, ctx| {
                write(expr, out, elem, builder, ctx);
                None
            });
        }
        call => {
            let (base, stages) = extract_fuse_chain(call, &Effects::default(), builder, ctx);
            let base_ty = base.ty();
            let read_elem_ty = combinator_read_elem_ty(base, builder, ctx);
            let source = LoopSource::lower(base, builder, ctx);
            let read_elem_ty = match source {
                LoopSource::Values(list) => checked_elem_ty(list, &base_ty, read_elem_ty, builder),
                _ => read_elem_ty,
            };
            let counters = fm_alloc_counters(&stages, 1, builder);
            emit_chain_loop(source, &base_ty, &read_elem_ty, &stages, &counters, builder, ctx, &mut |value, ty, _, b, _| {
                push_output(out, flat, elem, value, &ty, b);
            });
            fm_free_counters(&counters, builder);
        }
    }
}

/// Append all of `list`, the value of `source`, to `out`.
fn write_list(list: Temp, source: &TypedExpr, out: Temp, elem: &Type, builder: &mut FuncBuilder, ctx: &mut LowerCtx) {
    let list_ty = source.ty();
    let read = combinator_read_elem_ty(source, builder, ctx);
    let read = checked_elem_ty(list, &list_ty, read, builder);
    let done = super::bulk_append::offer_whole(elem, list, &list_ty, builder, ctx, |_, _| out);
    let flat = FlatElemKind::from_type(elem);
    emit_index_loop(LoopSource::Values(list), &list_ty, &read, builder, ctx, |_, value, b, _| {
        push_output(out, flat, elem, value, &read, b);
    });
    if let Some(done) = done {
        builder.terminate(Terminator::Jump(done));
        builder.switch_to(done);
    }
}
