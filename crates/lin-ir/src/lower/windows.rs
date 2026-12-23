//! A step (`map`, `for`, `reduce`, `some`, `every`) written over `sliding` or `chunk`, whose callback
//! only reads the window it is given, walks the source once: no list of windows is made.
//!
//! Inside the step the window is a start and a width in the source. `w[k]` reads the source,
//! `length` is the width, and `sum` and `product` of numbers loop over the range. Any other reader
//! is given a view of that range.
//!
//! The windows are otherwise all made before the step first runs, so neither the callback nor
//! anything else evaluated on the way may write a list.

use super::*;
use crate::ir::ListRange;

/// The windows one loop walks.
#[derive(Clone)]
pub(crate) struct WindowLoop {
    source: Temp,
    list_ty: Type,
    len: Temp,
    width: Temp,
    pub(crate) count: Temp,
    overlapping: bool,
    fixed_width: Option<i64>,
    /// The callback's window parameter.
    param: usize,
    needs_view: bool,
}

/// The window bound to a callback parameter in the current iteration.
#[derive(Clone)]
pub(crate) struct Window {
    /// The type an element of the source is read at.
    read_ty: Type,
    source_slot: usize,
    from_slot: usize,
    held_slot: usize,
    list_ty: Type,
    /// The width, where every window of the loop has it and it is written as a literal.
    proven_width: Option<i64>,
}

/// Run `lower`, then forget the windows it bound and mark their element reads as inside the source.
pub(crate) fn scoped<T>(builder: &mut FuncBuilder, lower: impl FnOnce(&mut FuncBuilder) -> T) -> T {
    let outer = builder.windows.clone();
    let result = lower(builder);
    builder.windows = outer;
    if !builder.inbounds_keys.is_empty() {
        for instruction in builder.blocks.iter_mut().flat_map(|b| b.instructions.iter_mut()) {
            if let Instruction::Index { key, nonneg, proven_inbounds, .. } = instruction {
                if builder.inbounds_keys.contains(key) {
                    (*nonneg, *proven_inbounds) = (true, true);
                }
            }
        }
    }
    result
}

/// The loop over the windows of `list`, for a step that hands each to parameter `position` of
/// `callback`. `others` are what else the step evaluates.
pub(crate) fn window_source(
    list: &TypedExpr,
    callback: &TypedExpr,
    position: usize,
    others: &[&TypedExpr],
    builder: &mut FuncBuilder,
    ctx: &mut LowerCtx,
) -> Option<LoopSource> {
    // A step over a window bound by an enclosing one.
    if let Some(window) = window_of(list, builder) {
        let (source_slot, from_slot, held_slot) = (window.source_slot, window.from_slot, window.held_slot);
        let from = widen(builder.slots[&from_slot], builder);
        let len = widen(builder.slots[&held_slot], builder);
        return Some(LoopSource::Range { list: builder.slots[&source_slot], from, len });
    }
    let found = match_windows(list, callback, position, others, builder, ctx)?;
    let Found { list, size, overlapping, param, needs_view } = found;
    let list_ty = list.ty();
    let fixed_width = match size {
        TypedExpr::IntLit(n, ..) if overlapping => Some((*n).max(1)),
        _ => None,
    };

    let read_ty = combinator_read_elem_ty(list, builder, ctx);
    let source = lower_expr(list, builder, ctx);
    let read_ty = checked_elem_ty(source, &list_ty, read_ty, builder);
    let size_raw = lower_expr(size, builder, ctx);
    let size32 = coerce_scalar_exact(size_raw, &size.ty(), &Type::Int32, builder);
    let size64 = widen(size32, builder);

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
    builder.window_loops.push(WindowLoop {
        source, list_ty, len, width, count, overlapping, fixed_width, param, needs_view,
    });
    let source_slot = ctx.fresh_view_slot();
    let from_slot = ctx.fresh_view_slot();
    let held_slot = ctx.fresh_view_slot();
    builder.slots.insert(source_slot, source);
    let loop_ = &builder.window_loops[builder.window_loops.len() - 1];
    let window = Window {
        read_ty, source_slot, from_slot, held_slot,
        list_ty: loop_.list_ty.clone(),
        proven_width: fixed_width,
    };
    builder.windows.insert(param, window);
    Some(LoopSource::Windows(builder.window_loops.len() - 1))
}

/// Start iteration `i` of window loop `id`: the value to hand the callback for the window.
pub(crate) fn enter_window(id: usize, i: Temp, builder: &mut FuncBuilder) -> Temp {
    let loop_ = builder.window_loops[id].clone();
    let from = if loop_.overlapping { i } else { int_op(BinOp::Mul, i, loop_.width, builder) };
    let held = if loop_.overlapping {
        loop_.width
    } else {
        let rest = int_op(BinOp::Sub, loop_.len, from, builder);
        choose(BinOp::Lt, rest, loop_.width, rest, loop_.width, builder)
    };
    let window = builder.windows[&loop_.param].clone();
    let from32 = narrow_loop_index(from, builder);
    let held32 = narrow_loop_index(held, builder);
    builder.slots.insert(window.from_slot, from32);
    builder.slots.insert(window.held_slot, held32);
    if !loop_.needs_view {
        // Every use of the window is rewritten, so nothing reads this.
        return builder.const_temp(Const::Null);
    }
    let end = int_op(BinOp::Add, from, held, builder);
    let end32 = narrow_loop_index(end, builder);
    let view = builder.alloc_temp(loop_.list_ty.clone());
    builder.emit(Instruction::CallIntrinsic {
        dst: view,
        intrinsic: Intrinsic::ListView { range: ListRange::Slice },
        args: vec![loop_.source, from32, end32],
        ret_ty: loop_.list_ty.clone(),
    });
    view
}

/// Element `i` of the window starting at `from` in `list`.
pub(crate) fn range_element(
    list: Temp,
    from: Temp,
    list_ty: &Type,
    elem_ty: &Type,
    i: Temp,
    builder: &mut FuncBuilder,
) -> Temp {
    let at = window_position(from, i, builder);
    read_element(list, list_ty, elem_ty, at, builder)
}

/// Where element `i` of the window starting at `from` is in the source.
pub(crate) fn window_position(from: Temp, i: Temp, builder: &mut FuncBuilder) -> Temp {
    let at = int_op(BinOp::Add, from, i, builder);
    builder.inbounds_keys.insert(at);
    at
}

/// Turn each `w[k]` of a window in `body` into a read of the source, whose key is a made-up slot
/// that stands for the position (see `lower_window_use`). `None` where `body` has none.
pub(crate) fn rewrite_window_reads(body: &TypedExpr, builder: &mut FuncBuilder, ctx: &mut LowerCtx) -> Option<TypedExpr> {
    fn rewrite(expr: &mut TypedExpr, builder: &mut FuncBuilder, ctx: &mut LowerCtx, changed: &mut bool) {
        lin_check::typed_ir::for_each_child_mut(expr, &mut |child| rewrite(child, builder, ctx, changed));
        let TypedExpr::Index { object, key, span, .. } = expr else { return };
        let Some(window) = window_of(peel_widening(object), builder).cloned() else { return };
        // The marker carries the whole read's span, which the bounds fault reports.
        let span = *span;
        let marker = ctx.fresh_view_slot();
        let written = std::mem::replace(key.as_mut(), TypedExpr::LocalGet { slot: marker, ty: Type::Int32, span });
        **object = TypedExpr::LocalGet { slot: window.source_slot, ty: window.list_ty.clone(), span };
        builder.window_keys.insert(marker, (written, window));
        *changed = true;
    }
    if builder.windows.is_empty() {
        return None;
    }
    let mut body = body.clone();
    let mut changed = false;
    rewrite(&mut body, builder, ctx, &mut changed);
    changed.then_some(body)
}

/// The position in the source a window read is of, and `length(w)`, `sum(w)` or `product(w)`.
pub(crate) fn lower_window_use(expr: &TypedExpr, builder: &mut FuncBuilder, ctx: &mut LowerCtx) -> Option<Temp> {
    match expr {
        TypedExpr::LocalGet { slot, .. } => {
            let (key, window) = builder.window_keys.get(slot)?.clone();
            let key_ty = key.ty();
            let raw = lower_expr(&key, builder, ctx);
            let k = coerce_scalar_exact(raw, &key_ty, &Type::Int64, builder);
            let proven = matches!((&key, window.proven_width),
                (TypedExpr::IntLit(n, ..), Some(width)) if (0..width).contains(n));
            if !proven {
                let held = widen(builder.slots[&window.held_slot], builder);
                let checked = builder.alloc_temp(Type::Null);
                builder.emit(Instruction::CallIntrinsic {
                    dst: checked, intrinsic: Intrinsic::CheckIndex, args: vec![k, held], ret_ty: Type::Null,
                });
            }
            let from = widen(builder.slots[&window.from_slot], builder);
            let at = int_op(BinOp::Add, from, k, builder);
            let at32 = narrow_loop_index(at, builder);
            builder.inbounds_keys.insert(at32);
            Some(at32)
        }
        TypedExpr::Call { func, args, result_type, .. } => {
            let [list] = args.as_slice() else { return None };
            let window = window_of(list, builder)?.clone();
            match callee_name(func, builder, ctx)?.as_str() {
                "length" => Some(builder.slots[&window.held_slot]),
                "sum" => Some(fold_window(&window, BinOp::Add, 0, result_type, builder, ctx)),
                "product" => Some(fold_window(&window, BinOp::Mul, 1, result_type, builder, ctx)),
                _ => None,
            }
        }
        _ => None,
    }
}

fn window_of<'a>(expr: &TypedExpr, builder: &'a FuncBuilder) -> Option<&'a Window> {
    let TypedExpr::LocalGet { slot, .. } = expr else { return None };
    builder.windows.get(slot)
}

/// The left fold `std/array`'s `sum` and `product` make, over the window's range of the source.
fn fold_window(
    window: &Window,
    op: BinOp,
    identity: i64,
    ty: &Type,
    builder: &mut FuncBuilder,
    ctx: &mut LowerCtx,
) -> Temp {
    let from = widen(builder.slots[&window.from_slot], builder);
    let held = widen(builder.slots[&window.held_slot], builder);
    let source = builder.slots[&window.source_slot];
    let init = match ty {
        Type::Float32 | Type::Float64 => builder.const_temp(Const::Float(identity as f64, ty.clone())),
        _ => builder.const_temp(Const::Int(identity, ty.clone())),
    };
    let zero = builder.const_temp(Const::Int(0, Type::Int64));
    let preheader = builder.current_block;
    let header = builder.alloc_block("window_fold_header");
    let body = builder.alloc_block("window_fold_body");
    let exit = builder.alloc_block("window_fold_exit");
    let i = builder.alloc_temp(Type::Int64);
    let i_next = builder.alloc_temp(Type::Int64);
    let acc = builder.alloc_temp(ty.clone());
    let next = builder.alloc_temp(ty.clone());
    builder.terminate(Terminator::Jump(header));
    builder.switch_to(header);
    builder.emit(Instruction::Phi { dst: i, ty: Type::Int64, incomings: vec![(zero, preheader), (i_next, body)] });
    builder.emit(Instruction::Phi { dst: acc, ty: ty.clone(), incomings: vec![(init, preheader), (next, body)] });
    let more = builder.alloc_temp(Type::Bool);
    builder.emit(Instruction::Binary {
        dst: more, op: BinOp::Lt, lhs: i, rhs: held, operand_ty: Type::Int64, ty: Type::Bool,
    });
    builder.terminate(Terminator::CondJump { cond: more, then_block: body, else_block: exit });
    builder.switch_to(body);
    let at = int_op(BinOp::Add, from, i, builder);
    builder.inbounds_keys.insert(at);
    let elem = read_element(source, &window.list_ty, &window.read_ty, at, builder);
    let elem = coerce_arg_to_param_repr(elem, &window.read_ty, ty, builder);
    builder.emit(Instruction::Binary { dst: next, op, lhs: acc, rhs: elem, operand_ty: ty.clone(), ty: ty.clone() });
    let one = builder.const_temp(Const::Int(1, Type::Int64));
    builder.emit(Instruction::Binary {
        dst: i_next, op: BinOp::Add, lhs: i, rhs: one, operand_ty: Type::Int64, ty: Type::Int64,
    });
    builder.terminate(Terminator::Jump(header));
    builder.switch_to(exit);
    acc
}

struct Found<'a> {
    list: &'a TypedExpr,
    size: &'a TypedExpr,
    overlapping: bool,
    param: usize,
    needs_view: bool,
}

/// Whether `list` is a call of `sliding` or `chunk` that the step need not make.
pub(crate) fn is_window_step(
    list: &TypedExpr,
    callback: &TypedExpr,
    position: usize,
    others: &[&TypedExpr],
    builder: &FuncBuilder,
    ctx: &LowerCtx,
) -> bool {
    match_windows(list, callback, position, others, builder, ctx).is_some()
}

fn match_windows<'a>(
    windows: &'a TypedExpr,
    callback: &TypedExpr,
    position: usize,
    others: &[&TypedExpr],
    builder: &FuncBuilder,
    ctx: &LowerCtx,
) -> Option<Found<'a>> {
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
    if bare_fn_call_target(callback, builder, ctx).is_some() {
        return None;
    }
    let (params, body) = inlinable_local_fn(callback, builder, ctx)?;
    let param = params.get(position).filter(|p| matches!(&p.ty, Type::Array(e) if e == elem))?;
    let mut needs_view = false;
    if !only_read(&body, param.slot, elem, &mut needs_view, builder, ctx)
        || ctx.effects.of_body(&params, &body).writes_lists()
        || others.iter().any(|e| ctx.effects.of_body(&[], e).writes_lists())
    {
        return None;
    }
    Some(Found { list, size, overlapping, param: param.slot, needs_view })
}

/// Whether `body` only reads the list bound to `slot`: it cannot keep the list, pass it on or change
/// it. Sets `needs_view` where some use has to see it as a list.
fn only_read(
    body: &TypedExpr,
    slot: usize,
    elem: &Type,
    needs_view: &mut bool,
    builder: &FuncBuilder,
    ctx: &LowerCtx,
) -> bool {
    let is_list = |e: &TypedExpr| matches!(peel_widening(e), TypedExpr::LocalGet { slot: s, .. } if *s == slot);
    let is_bare = |e: &TypedExpr| matches!(e, TypedExpr::LocalGet { slot: s, .. } if *s == slot);
    match body {
        TypedExpr::LocalGet { slot: s, .. } => *s != slot,
        TypedExpr::LocalSet { slot: s, value, .. } => {
            *s != slot && only_read(value, slot, elem, needs_view, builder, ctx)
        }
        TypedExpr::Function { captures, .. } => captures.iter().all(|c| c.outer_slot != slot),
        TypedExpr::Index { object, key, .. } if is_list(object) => {
            *needs_view |= !(is_bare(object) && key.ty().is_integer());
            only_read(key, slot, elem, needs_view, builder, ctx)
        }
        TypedExpr::Call { func, args, result_type, partial: false, .. } if args.first().is_some_and(is_list) => {
            let direct = args.len() == 1
                && is_bare(&args[0])
                && match callee_name(func, builder, ctx).as_deref() {
                    Some("length") => true,
                    Some("sum" | "product") => result_type == elem && FlatElemKind::from_type(elem).is_some(),
                    _ => false,
                };
            // A step over the window with a written callback loops over the range itself.
            let direct = direct || is_bare(&args[0]) && loops_in_place(func, args, result_type, builder, ctx);
            if !direct {
                if !is_reader(func, builder, ctx) {
                    return false;
                }
                *needs_view = true;
            }
            args[1..].iter().all(|a| only_read(a, slot, elem, needs_view, builder, ctx))
        }
        _ => {
            let mut read = true;
            crate::monomorphize::for_each_child(body, &mut |child| {
                read = read && only_read(child, slot, elem, needs_view, builder, ctx)
            });
            read
        }
    }
}

/// Whether the call is a `for`, `some`, `every` or `reduce` that `window_source` can give a range.
fn loops_in_place(
    func: &TypedExpr,
    args: &[TypedExpr],
    result_type: &Type,
    builder: &FuncBuilder,
    ctx: &LowerCtx,
) -> bool {
    let callback = match (callee_name(func, builder, ctx).as_deref(), args) {
        (Some("for" | "some" | "every"), [_, callback]) => callback,
        (Some("reduce"), [_, _, callback]) if is_inline_scalar(result_type) => callback,
        _ => return false,
    };
    bare_fn_call_target(callback, builder, ctx).is_none() && inlinable_local_fn(callback, builder, ctx).is_some()
}

fn widen(value: Temp, builder: &mut FuncBuilder) -> Temp {
    let dst = builder.alloc_temp(Type::Int64);
    builder.emit(Instruction::Coerce { dst, src: value, from_ty: Type::Int32, to_ty: Type::Int64 });
    dst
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
