//! Direct reads of a number list whose storage the static type does not prove.
//!
//! A `T[]` of numbers is usually a packed buffer, but it can be a tagged one (a list inside an
//! `AnyVal` passed on without a test, a `[]` + `push` build). A combinator over such a source tests
//! the buffer's `elem_tag` once and is lowered twice: a loop that loads elements directly, and the
//! tag-checking loop. With a callback too large to copy it is lowered once, and each read tests the
//! tag and loads unboxed.

use lin_check::typed_ir::{for_each_child_mut, TypedExpr, TypedStmt};

use super::*;

/// The largest argument expressions (callback bodies included) worth emitting twice.
const MAX_DUPLICATED_NODES: usize = 48;

pub(crate) fn version_over_packed_source(
    name: &str,
    args: &[TypedExpr],
    result_type: &Type,
    builder: &mut FuncBuilder,
    ctx: &mut LowerCtx,
) -> Option<Temp> {
    let callback = match name {
        "lin_for" | "lin_while" | "lin_map" | "lin_filter" | "lin_some" | "lin_every" | "lin_find" => 1,
        "lin_reduce" => 2,
        _ => return None,
    };
    if args.len() <= callback {
        return None;
    }
    let (base, stages) = match name {
        "lin_for" | "lin_map" | "lin_filter" | "lin_reduce" => {
            let terminal = terminal_effects(&args[callback], &extra_args(name, args), builder, ctx);
            extract_fuse_chain(&args[0], &terminal, builder, ctx)
        }
        // A search fuses only some chains; any other is lowered whole, as the source.
        _ => match extract_fuse_chain(&args[0], &terminal_effects(&args[callback], &[], builder, ctx), builder, ctx) {
            (base, stages) if splices_every_flatmap(&stages) => (base, stages),
            _ => (&args[0], Vec::new()),
        },
    };
    // A step over `sliding` or `chunk` walks the list they are called on, so that is what is tested.
    let innermost = if stages.is_empty() {
        is_window_step(base, &args[callback], usize::from(name == "lin_reduce"), &extra_args(name, args), builder, ctx)
    } else {
        let mut call = &args[0];
        for _ in 1..stages.len() {
            let TypedExpr::Call { args, .. } = call else { unreachable!("a fused stage is a call") };
            call = &args[0];
        }
        let TypedExpr::Call { args: stage, .. } = call else { unreachable!("a fused stage is a call") };
        stage.len() == 2 && is_window_step(base, &stage[1], 0, &[], builder, ctx)
    };
    let (base, size) = match base {
        TypedExpr::Call { args, .. } if innermost => (&args[0], Some(&args[1])),
        _ => (base, None),
    };
    let base = base.clone();
    // A window of an enclosing step is read out of its source, not out of a list of its own.
    if matches!(&base, TypedExpr::LocalGet { slot, .. } if builder.windows.contains_key(slot)) {
        return None;
    }
    // Of a reversed walk the list it reads is the one to test.
    let (base, reversal) = match reversed_list(&base, ctx).filter(|_| ctx.reversed_walks.contains(&base.span())) {
        Some(list) => (list.clone(), Some(base.clone())),
        None => (base, None),
    };
    let Type::Array(elem) = base.ty() else { return None };
    if Type::packed_sealed_elem(&elem).is_some() {
        if size.is_some() {
            return None;
        }
        return version_over_record_pointers(name, args, result_type, &stages, &base, reversal.as_ref(), builder, ctx);
    }
    FlatElemKind::from_type(&elem)?;
    // A source this rewrite has already named keeps the read chosen for it.
    let decided = matches!(&base, TypedExpr::LocalGet { slot, .. }
        if ctx.tagged_source_slots.contains(slot) || ctx.checked_source_slots.contains(slot));
    // A walk over a map's slots has no list to test.
    let walked = map_walk_source(&base, ctx).is_some() && ctx.map_walks.contains(&base.span());
    if walked || decided || is_provably_flat_producer(&base, builder, ctx) {
        return None;
    }

    // Only a callback that is inlined or called directly gains from an unboxed element.
    let inlined = inlinable_local_fn(&args[callback], builder, ctx);
    if inlined.is_none() {
        bare_fn_call_target(&args[callback], builder, ctx)?;
    }
    let copied = inlined.iter().map(|(_, body)| body).chain(stages.iter().map(|stage| {
        let (FuseStage::Map { body, .. } | FuseStage::Filter { body, .. } | FuseStage::FlatMap { body, .. }) = stage;
        body
    }));
    let copied = copied.chain(size).chain(args.iter().enumerate().skip(1).filter(|(i, _)| *i != callback).map(|(_, a)| a));
    let nodes = copied.map(node_count).try_fold(0, |total, n| Some(total + n?));
    let copyable = nodes.is_some_and(|n| n <= MAX_DUPLICATED_NODES);

    let span = base.span();
    let base_ty = base.ty();
    let local = |slot: usize, ty: &Type| TypedExpr::LocalGet { slot, ty: ty.clone(), span };
    let bind = |slot: usize, value: TypedExpr, ty: Type| TypedStmt::Val {
        slot, name: None, value, ty, annotated: false, span,
    };
    let call_over = |slot: usize, func_slot: usize| {
        let depth = stages.len() + usize::from(size.is_some());
        let list = walked_as(local(slot, &base_ty), reversal.as_ref());
        step_over(args, depth, list, local(func_slot, &Type::Null), result_type, span)
    };

    let [source, packed_source, is_packed, combinator, test] = std::array::from_fn(|_| ctx.fresh_slot());
    builder.intrinsic_slots.insert(combinator, name.to_string());
    if !copyable {
        ctx.checked_source_slots.insert(source);
        let checked = TypedExpr::Block {
            stmts: vec![bind(source, base, base_ty.clone())],
            expr: Box::new(call_over(source, combinator)),
            ty: result_type.clone(),
            span,
        };
        let outer = builder.checked_read_temps.clone();
        let out = lower_expr(&checked, builder, ctx);
        builder.checked_read_temps = outer;
        return Some(out);
    }
    builder.intrinsic_slots.insert(test, "lin_array_is_packed".to_string());
    builder.flat_val_slots.insert(packed_source);
    ctx.tagged_source_slots.insert(source);

    let check = TypedExpr::Call {
        func: Box::new(local(test, &Type::Null)),
        args: vec![local(source, &base_ty)],
        result_type: Type::Bool,
        is_tail: false,
        partial: false,
        span,
    };
    // A packed buffer stays packed, so this one test holds for the whole loop, whatever the callback
    // does. A tagged one can be packed under the loop, so the other arm tests on every read.
    let versioned = TypedExpr::Block {
        stmts: vec![bind(source, base, base_ty.clone()), bind(is_packed, check, Type::Bool)],
        expr: Box::new(TypedExpr::If {
            cond: Box::new(local(is_packed, &Type::Bool)),
            then_br: Box::new(TypedExpr::Block {
                stmts: vec![bind(packed_source, local(source, &base_ty), base_ty.clone())],
                expr: Box::new(call_over(packed_source, combinator)),
                ty: result_type.clone(),
                span,
            }),
            else_br: Box::new(call_over(source, combinator)),
            result_type: result_type.clone(),
            span,
        }),
        ty: result_type.clone(),
        span,
    };
    // The tagged arm's mark is for its own reads: a later loop over the same list chooses again.
    let outer = builder.checked_read_temps.clone();
    let out = lower_expr(&versioned, builder, ctx);
    builder.checked_read_temps = outer;
    Some(out)
}

/// `list` as the step walks it: itself, or through the call that reverses it.
fn walked_as(list: TypedExpr, reversal: Option<&TypedExpr>) -> TypedExpr {
    let Some(reversal) = reversal else { return list };
    let mut call = reversal.clone();
    if let TypedExpr::Call { args, .. } = &mut call {
        args[0] = list;
    }
    call
}

/// The step `args` calls, `func` applied again, with the list `depth` calls down replaced by `list`.
fn step_over(args: &[TypedExpr], depth: usize, list: TypedExpr, func: TypedExpr, result_type: &Type, span: Span) -> TypedExpr {
    let mut args = args.to_vec();
    let mut source = &mut args[0];
    for _ in 0..depth {
        let TypedExpr::Call { args: inner, .. } = source else { unreachable!("a fused stage is a call") };
        source = &mut inner[0];
    }
    *source = list;
    TypedExpr::Call { func: Box::new(func), args, result_type: result_type.clone(), is_tail: false, partial: false, span }
}

/// A step over a record list that writes no list. A list that holds its records by pointer is walked
/// borrowing each one, which spares a reference count per element; the ownership pass takes one
/// where an element is kept.
fn version_over_record_pointers(
    name: &str,
    args: &[TypedExpr],
    result_type: &Type,
    stages: &[FuseStage],
    base: &TypedExpr,
    reversal: Option<&TypedExpr>,
    builder: &mut FuncBuilder,
    ctx: &mut LowerCtx,
) -> Option<Temp> {
    let callback = if name == "lin_reduce" { 2 } else { 1 };
    let decided = matches!(base, TypedExpr::LocalGet { slot, .. }
        if ctx.record_pointer_slots.contains(slot) || ctx.tagged_source_slots.contains(slot)
            || ctx.records_source_slots.contains(slot));
    // A walk over a map's slots has no list to test.
    let walked = map_walk_source(base, ctx).is_some() && ctx.map_walks.contains(&base.span());
    if decided || walked {
        return None;
    }
    let inlined = inlinable_local_fn(&args[callback], builder, ctx);
    if inlined.is_none() {
        bare_fn_call_target(&args[callback], builder, ctx)?;
    }
    // A callback that only reads scalar fields of its record already reads them in place.
    let element = usize::from(name == "lin_reduce");
    if stages.is_empty() && matches!(name, "lin_for" | "lin_map" | "lin_reduce")
        && inlined.as_ref().is_some_and(|(params, body)| params.get(element).is_some_and(|p| elem_view_eligible(p.slot, body, ctx)))
    {
        return None;
    }
    if terminal_effects(&args[callback], &extra_args(name, args), builder, ctx).writes_lists() {
        return None;
    }
    let copied = inlined.iter().map(|(_, body)| body).chain(stages.iter().map(|stage| {
        let (FuseStage::Map { body, .. } | FuseStage::Filter { body, .. } | FuseStage::FlatMap { body, .. }) = stage;
        body
    }));
    let copied = copied.chain(args.iter().enumerate().skip(1).filter(|(i, _)| *i != callback).map(|(_, a)| a));
    let nodes = copied.map(node_count).try_fold(0, |total, n| Some(total + n?))?;
    if nodes > MAX_DUPLICATED_NODES {
        return None;
    }

    let span = base.span();
    let base_ty = base.ty();
    let local = |slot: usize, ty: &Type| TypedExpr::LocalGet { slot, ty: ty.clone(), span };
    let bind = |slot: usize, value: TypedExpr, ty: Type| TypedStmt::Val {
        slot, name: None, value, ty, annotated: false, span,
    };
    let [source, pointers, holds, combinator, test] = std::array::from_fn(|_| ctx.fresh_slot());
    builder.intrinsic_slots.insert(combinator, name.to_string());
    builder.intrinsic_slots.insert(test, "lin_array_holds_record_pointers".to_string());
    ctx.tagged_source_slots.insert(source);
    ctx.record_pointer_slots.insert(pointers);
    let over = |slot: usize| {
        let list = walked_as(local(slot, &base_ty), reversal);
        step_over(args, stages.len(), list, local(combinator, &Type::Null), result_type, span)
    };
    let check = TypedExpr::Call {
        func: Box::new(local(test, &Type::Null)),
        args: vec![local(source, &base_ty)],
        result_type: Type::Bool,
        is_tail: false,
        partial: false,
        span,
    };
    let versioned = TypedExpr::Block {
        stmts: vec![bind(source, base.clone(), base_ty.clone()), bind(holds, check, Type::Bool)],
        expr: Box::new(TypedExpr::If {
            cond: Box::new(local(holds, &Type::Bool)),
            then_br: Box::new(TypedExpr::Block {
                stmts: vec![bind(pointers, local(source, &base_ty), base_ty.clone())],
                expr: Box::new(over(pointers)),
                ty: result_type.clone(),
                span,
            }),
            else_br: Box::new(over(source)),
            result_type: result_type.clone(),
            span,
        }),
        ty: result_type.clone(),
        span,
    };
    Some(lower_expr(&versioned, builder, ctx))
}

/// What a step evaluates besides its list and callback.
fn extra_args<'a>(name: &str, args: &'a [TypedExpr]) -> Vec<&'a TypedExpr> {
    if name == "lin_reduce" { vec![&args[1]] } else { Vec::new() }
}

/// A `filter` of a record list with a literal predicate. The list can be stored tagged under its
/// static type, and the kept elements must be the list's own, so the storage is tested: records are
/// read directly, and any other list is filtered through its boxed elements.
pub(crate) fn version_over_record_source(
    name: &str,
    args: &[TypedExpr],
    result_type: &Type,
    builder: &mut FuncBuilder,
    ctx: &mut LowerCtx,
) -> Option<Temp> {
    if name != "lin_filter" || !matches!(args.get(1), Some(TypedExpr::Function { .. })) {
        return None;
    }
    let base_ty = args[0].ty();
    let Type::Array(elem) = &base_ty else { return None };
    Type::packed_sealed_elem(elem)?;
    // A walk over a map's slots reads each record as the map holds it.
    let walked = map_walk_source(&args[0], ctx).is_some() && ctx.map_walks.contains(&args[0].span());
    if walked || matches!(&args[0], TypedExpr::LocalGet { slot, .. }
        if ctx.records_source_slots.contains(slot) || ctx.record_pointer_slots.contains(slot))
    {
        return None;
    }

    let span = args[0].span();
    let local = |slot: usize, ty: &Type| TypedExpr::LocalGet { slot, ty: ty.clone(), span };
    let [source, combinator, test] = std::array::from_fn(|_| ctx.fresh_slot());
    builder.intrinsic_slots.insert(combinator, name.to_string());
    builder.intrinsic_slots.insert(test, "lin_array_is_records".to_string());
    ctx.records_source_slots.insert(source);
    let call = |func_slot: usize, args: Vec<TypedExpr>, result_type: Type| TypedExpr::Call {
        func: Box::new(local(func_slot, &Type::Null)),
        args,
        result_type,
        is_tail: false,
        partial: false,
        span,
    };
    let boxed = TypedExpr::Coerce {
        expr: Box::new(local(source, &base_ty)),
        from: base_ty.clone(),
        to: Type::TypeVar(u32::MAX),
        span,
    };
    let versioned = TypedExpr::Block {
        stmts: vec![TypedStmt::Val {
            slot: source, name: None, value: args[0].clone(), ty: base_ty.clone(), annotated: false, span,
        }],
        expr: Box::new(TypedExpr::If {
            cond: Box::new(call(test, vec![local(source, &base_ty)], Type::Bool)),
            then_br: Box::new(call(combinator, vec![local(source, &base_ty), args[1].clone()], result_type.clone())),
            else_br: Box::new(call(combinator, vec![boxed, args[1].clone()], result_type.clone())),
            result_type: result_type.clone(),
            span,
        }),
        ty: result_type.clone(),
        span,
    };
    Some(lower_expr(&versioned, builder, ctx))
}

/// The size of `e`, or `None` when it holds a function literal, which a second copy would compile
/// twice.
pub(crate) fn node_count(e: &TypedExpr) -> Option<usize> {
    fn walk(e: &mut TypedExpr, nodes: &mut usize, closure: &mut bool) {
        *nodes += 1;
        *closure |= matches!(e, TypedExpr::Function { .. });
        for_each_child_mut(e, &mut |c| walk(c, nodes, closure));
    }
    let (mut nodes, mut closure) = (0, false);
    walk(&mut e.clone(), &mut nodes, &mut closure);
    (!closure).then_some(nodes)
}
