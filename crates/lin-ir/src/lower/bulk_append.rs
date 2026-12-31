//! A loop which only pushes the elements of a list, or of a part of one, onto another list is first
//! offered to the runtime, which copies them in one go or does nothing. The loop stays for what it
//! leaves: short runs, lists which store their elements differently, and every fault.

use lin_check::typed_ir::{TypedExpr, TypedParam};
use lin_check::types::Type;
use lin_parse::ast::BinOp;

use super::combinator::combinator_callee_name;
use super::expr::lower_expr;
use super::{FuncBuilder, LowerCtx};
use crate::ir::{CallTarget, Const, FlatElemKind, Instruction, Temp, Terminator};

/// Fewer elements than this are pushed one at a time: the call would cost more than it saves.
const MIN_RUN: i64 = 9;

/// `for` pushes `source`'s elements onto `target`: all of them, or those at the loop's counter.
pub(super) struct Append<'a> {
    pub target: &'a TypedExpr,
    pub source: &'a TypedExpr,
}

/// The `concat` of two lists of one record type, converted to a list of that type as the checker
/// writes it. Where both store pointers to records of exactly that type, the pointers are copied into
/// one list, which is what converting the `concat` gives. Otherwise it is lowered as written.
pub(super) fn lower_record_concat(expr: &TypedExpr, builder: &mut FuncBuilder, ctx: &mut LowerCtx) -> Option<Temp> {
    let TypedExpr::Coerce { expr: converted, to, .. } = expr else { return None };
    // In a generic function, the conversion is a check of the `AnyVal` result inside the coercion.
    let call = match &**converted {
        TypedExpr::FromJson { check: true, tested: false, target, value, .. } if target == to => value,
        other => other,
    };
    let TypedExpr::Call { func, args, result_type, partial: false, span, .. } = call else { return None };
    let [a, b] = args.as_slice() else { return None };
    let Type::Array(elem) = to else { return None };
    if ctx.plain_concat
        || !matches!(**elem, Type::Object { sealed: true, .. })
        || a.ty() != *to
        || b.ty() != *to
        || combinator_callee_name(call, builder, ctx) != Some("concat")
    {
        return None;
    }
    // The operands are evaluated once, and both ways read them.
    let params: Vec<TypedParam> = [a, b]
        .iter()
        .map(|_| {
            ctx.next_slot += 1;
            TypedParam { slot: ctx.next_slot - 1, name: String::new(), ty: to.clone(), default: None }
        })
        .collect();
    let lists = [lower_expr(a, builder, ctx), lower_expr(b, builder, ctx)];
    for (param, list) in params.iter().zip(lists) {
        builder.slots.insert(param.slot, list);
    }
    let empty = TypedExpr::MakeArray { elements: Vec::new(), spreads: Vec::new(), ty: to.clone(), span: *span };
    let joined = lower_expr(&empty, builder, ctx);
    let copied = builder.alloc_temp(Type::Bool);
    builder.emit(Instruction::Call {
        dst: copied,
        callee: CallTarget::Named("lin_record_list_concat".to_string()),
        args: vec![joined, lists[0], lists[1]],
        ret_ty: Type::Bool,
    });
    let copy_block = builder.current_block;
    let convert = builder.alloc_block("concat_convert");
    let done = builder.alloc_block("concat_done");
    builder.terminate(Terminator::CondJump { cond: copied, then_block: done, else_block: convert });
    builder.switch_to(convert);
    let read = |param: &TypedParam| TypedExpr::LocalGet { slot: param.slot, ty: to.clone(), span: *span };
    let call = TypedExpr::Call {
        func: func.clone(),
        args: params.iter().map(read).collect(),
        result_type: result_type.clone(),
        is_tail: false,
        partial: false,
        span: *span,
    };
    let mut written = expr.clone();
    if let TypedExpr::Coerce { expr: converted, .. } = &mut written {
        match &mut **converted {
            TypedExpr::FromJson { value, .. } => **value = call,
            other => *other = call,
        }
    }
    ctx.plain_concat = true;
    let converted = lower_expr(&written, builder, ctx);
    ctx.plain_concat = false;
    let convert_end = builder.current_block;
    builder.terminate(Terminator::Jump(done));
    builder.switch_to(done);
    let dst = builder.alloc_temp(to.clone());
    builder.emit(Instruction::Phi { dst, ty: to.clone(), incomings: vec![(joined, copy_block), (converted, convert_end)] });
    Some(dst)
}

/// Matches `source.for(x => target.push(x))` (`counted` false) and the body of
/// `range(a, b).for(i => target.push(source[i]))` (`counted` true).
pub(super) fn match_append<'a>(
    receiver: Option<&'a TypedExpr>,
    callback: &'a TypedExpr,
    ctx: &LowerCtx,
    builder: &FuncBuilder,
) -> Option<Append<'a>> {
    let TypedExpr::Function { params, body, .. } = callback else { return None };
    let [TypedParam { slot: param, ty: param_ty, .. }, ..] = params.as_slice() else { return None };
    let TypedExpr::Call { func, args, partial: false, .. } = only_expr(body) else { return None };
    let TypedExpr::LocalGet { slot: callee, .. } = &**func else { return None };
    let [target, item] = args.as_slice() else { return None };
    if !is_push(*callee, ctx, builder) || params.iter().any(|p| is_local(target, p.slot)) {
        return None;
    }
    let source = match (receiver, item) {
        (Some(list), TypedExpr::LocalGet { slot, .. }) if slot == param => list,
        (None, TypedExpr::Index { object, key, .. }) if is_local(key, *param) => &**object,
        _ => return None,
    };
    if !is_read(target) || !is_read(source) || params.iter().any(|p| is_local(source, p.slot)) {
        return None;
    }
    let (Type::Array(into), Type::Array(from)) = (target.ty(), source.ty()) else { return None };
    let copied = copyable(&into, &from) && *from == item.ty() && (receiver.is_none() || *param_ty == *from);
    copied.then_some(Append { target, source })
}

/// Whether an element of a `from` list is put into an `into` list as it is.
fn copyable(into: &Type, from: &Type) -> bool {
    into == from && (FlatElemKind::from_type(from).is_some() || matches!(from, Type::Bool | Type::Str | Type::Object { .. }))
}

/// The one expression a callback's body is, however it is laid out.
fn only_expr(body: &TypedExpr) -> &TypedExpr {
    match body {
        TypedExpr::Block { stmts, expr, .. } if stmts.is_empty() => only_expr(expr),
        _ => body,
    }
}

fn is_local(e: &TypedExpr, slot: usize) -> bool {
    matches!(e, TypedExpr::LocalGet { slot: s, .. } if *s == slot)
}

/// A variable or a field of one: reading it again gives the same list and does nothing else.
fn is_read(e: &TypedExpr) -> bool {
    match e {
        TypedExpr::LocalGet { .. } => true,
        TypedExpr::FieldGet { object, .. } => is_read(object),
        TypedExpr::Index { object, key, .. } => matches!(**key, TypedExpr::StringLit(..)) && is_read(object),
        _ => false,
    }
}

fn is_push(slot: usize, ctx: &LowerCtx, builder: &FuncBuilder) -> bool {
    builder.intrinsic_slots.get(&slot).is_some_and(|name| name == "lin_push")
        || ctx.import_fn_slots.get(&slot).is_some_and(|(symbol, _)| symbol.split('$').next() == Some("std_array_push"))
        || ctx.push_spec_slots.contains(&slot)
}

/// Branch to `done` where the runtime appends `source[start..end]` to `target`, and otherwise leave
/// the builder in the block which pushes them. Both ends are `Int64`. `lists` gives the target and
/// the source, and runs only for a run long enough to copy: a loop of no turns reads neither.
pub(super) fn emit_guard(
    start: Temp,
    end: Temp,
    builder: &mut FuncBuilder,
    ctx: &mut LowerCtx,
    lists: impl FnOnce(&mut FuncBuilder, &mut LowerCtx) -> (Temp, Temp),
) -> crate::ir::BlockId {
    let count = builder.alloc_temp(Type::Int64);
    builder.emit(Instruction::Binary { dst: count, op: BinOp::Sub, lhs: end, rhs: start, operand_ty: Type::Int64, ty: Type::Int64 });
    let min = builder.const_temp(Const::Int(MIN_RUN, Type::Int64));
    let long = builder.alloc_temp(Type::Bool);
    builder.emit(Instruction::Binary { dst: long, op: BinOp::GtEq, lhs: count, rhs: min, operand_ty: Type::Int64, ty: Type::Bool });
    let bulk = builder.alloc_block("append_bulk");
    let each = builder.alloc_block("append_each");
    let done = builder.alloc_block("append_done");
    builder.terminate(Terminator::CondJump { cond: long, then_block: bulk, else_block: each });
    builder.switch_to(bulk);
    let (target, source) = lists(builder, ctx);
    let appended = builder.alloc_temp(Type::Bool);
    builder.emit(Instruction::Call {
        dst: appended,
        callee: CallTarget::Named("lin_list_append_range".to_string()),
        args: vec![target, source, start, end],
        ret_ty: Type::Bool,
    });
    builder.terminate(Terminator::CondJump { cond: appended, then_block: done, else_block: each });
    builder.switch_to(each);
    done
}

/// Where all of `source` is about to be pushed onto the list of `into` which `target` gives: offer it
/// to the runtime first, and return the block to continue at after the pushes.
pub(super) fn offer_whole(
    into: &Type,
    source: Temp,
    source_ty: &Type,
    builder: &mut FuncBuilder,
    ctx: &mut LowerCtx,
    target: impl FnOnce(&mut FuncBuilder, &mut LowerCtx) -> Temp,
) -> Option<crate::ir::BlockId> {
    let Type::Array(from) = source_ty else { return None };
    if !copyable(into, from) {
        return None;
    }
    let len = builder.alloc_temp(Type::Int64);
    builder.emit(Instruction::CallIntrinsic { dst: len, intrinsic: crate::ir::Intrinsic::Length, args: vec![source], ret_ty: Type::Int64 });
    let zero = builder.const_temp(Const::Int(0, Type::Int64));
    Some(emit_guard(zero, len, builder, ctx, |b, c| (target(b, c), source)))
}

fn elem_of(list: &Type) -> Type {
    match list {
        Type::Array(elem) => (**elem).clone(),
        other => other.clone(),
    }
}

/// `list.for(x => target.push(x))` with the bulk copy in front of the loop `each` lowers.
pub(super) fn lower_list_append(
    append: Append,
    builder: &mut FuncBuilder,
    ctx: &mut LowerCtx,
    each: impl FnOnce(&mut FuncBuilder, &mut LowerCtx),
) -> Temp {
    let source = lower_expr(append.source, builder, ctx);
    let into = elem_of(&append.target.ty());
    let done = offer_whole(&into, source, &append.source.ty(), builder, ctx, |b, c| lower_expr(append.target, b, c))
        .expect("a matched append");
    each(builder, ctx);
    builder.terminate(Terminator::Jump(done));
    builder.switch_to(done);
    builder.const_temp(Const::Null)
}
