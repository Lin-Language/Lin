//! `zip(a, b)` consumed pair by pair: the two lists are read directly and no pair or pair list is
//! built. A lone `map`, `reduce` or `for` walks them itself; a longer chain, a search and `zipWith`
//! are rewritten to the same chain over the positions of the shorter list, which then fuses as any
//! chain over a `range` does.
//!
//! A chain over `entries(m)` of a typed map is rewritten the same way, over the positions of the
//! map's entries.
//!
//! Sound only when a pair is used as nothing but `pair[0]` and `pair[1]` and no callback can write
//! what the pairs are read from (a list for `zip`, a map for `entries`), since the elements are then
//! read as the loop reaches them rather than all before the first call.

use super::*;
use lin_check::typed_ir::Capture;

/// A matched `zip(a, b)` receiver, with the callback's pair parameter split into one per list.
pub(crate) struct ZipCallback {
    a: TypedExpr,
    b: TypedExpr,
    pub(crate) params: Vec<TypedParam>,
    pub(crate) body: TypedExpr,
}

/// The lowered lists of a [`ZipCallback`].
pub(crate) struct ZipLoop {
    pub(crate) a: Temp,
    pub(crate) a_ty: Type,
    pub(crate) a_elem_ty: Type,
    b: Temp,
    b_ty: Type,
    pub(crate) b_elem_ty: Type,
    /// The shorter length, an `Int64`.
    pub(crate) len: Temp,
}

/// `receiver.combinator(callback)` where `receiver` is `zip(a, b)` and the callback takes the pair as
/// its parameter `pair_pos`.
pub(crate) fn match_zip_callback(
    receiver: &TypedExpr,
    callback: &TypedExpr,
    pair_pos: usize,
    builder: &FuncBuilder,
    ctx: &LowerCtx,
) -> Option<ZipCallback> {
    let receiver = peel_receiver(receiver, builder, ctx);
    let TypedExpr::Call { func, args, partial: false, .. } = receiver else { return None };
    let TypedExpr::LocalGet { slot, .. } = func.as_ref() else { return None };
    let is_zip = ctx.combinator_spec_slots.get(slot) == Some(&"zip")
        || ctx.import_fn_slots.get(slot).is_some_and(|(sym, _)| sym.split('$').next() == Some("std_array_zip"));
    let [a, b] = args.as_slice() else { return None };
    if !is_zip {
        return None;
    }
    let (Type::Array(a_elem), Type::Array(b_elem)) = (a.ty(), b.ty()) else { return None };
    let (params, body) = inlinable_local_fn(callback, builder, ctx)?;
    let pair = params.get(pair_pos)?;
    let Type::FixedArray(components) = &pair.ty else { return None };
    if components.as_slice() != [(*a_elem).clone(), (*b_elem).clone()] {
        return None;
    }
    // Slots no checked binding uses, distinct for each pair parameter.
    let base = usize::MAX / 4 + pair.slot * 2;
    let split = PairSplit { pair: pair.slot, slots: [base, base + 1], tys: [*a_elem, *b_elem], strict: true };
    let mut body = body.clone();
    if !split.rewrite(&mut body, ctx) {
        return None;
    }
    let component = |k: usize| TypedParam {
        slot: split.slots[k],
        name: format!("{}{}", pair.name, k),
        ty: split.tys[k].clone(),
        default: None,
    };
    let mut new_params = params.to_vec();
    new_params.splice(pair_pos..=pair_pos, [component(0), component(1)]);
    Some(ZipCallback { a: a.clone(), b: b.clone(), params: new_params, body })
}

/// A `[k, v]` callback parameter used as nothing but `pair[0]` and `pair[1]`, as the destructured
/// form of it: the pair's slot, each component's slot and type, and the body reading those.
pub(crate) fn split_pair_param(
    params: &[TypedParam],
    body: &TypedExpr,
    ctx: &LowerCtx,
) -> Option<(usize, usize, Type, usize, Type, TypedExpr)> {
    let [pair] = params else { return None };
    let Type::FixedArray(components) = &pair.ty else { return None };
    let [first, second] = <[Type; 2]>::try_from(components.clone()).ok()?;
    let base = usize::MAX / 4 + pair.slot * 2;
    let split = PairSplit { pair: pair.slot, slots: [base, base + 1], tys: [first.clone(), second.clone()], strict: false };
    let mut body = body.clone();
    split.rewrite(&mut body, ctx).then_some((pair.slot, base, first, base + 1, second, body))
}

struct PairSplit {
    pair: usize,
    slots: [usize; 2],
    tys: [Type; 2],
    /// Also refuse a body that could write a list.
    strict: bool,
}

impl PairSplit {
    fn is_pair(&self, e: &TypedExpr) -> bool {
        matches!(e, TypedExpr::LocalGet { slot, .. } if *slot == self.pair)
    }

    /// Replace `pair[k]` with a read of component `k`. False when the pair is used as a whole value, or
    /// the body does something that could write a list.
    fn rewrite(&self, e: &mut TypedExpr, ctx: &LowerCtx) -> bool {
        match e {
            TypedExpr::Index { object, key, result_type, span } if self.is_pair(object) => {
                let k = match key.as_ref() {
                    TypedExpr::IntLit(k @ (0 | 1), ..) => *k as usize,
                    _ => return false,
                };
                if *result_type != self.tys[k] {
                    return false;
                }
                *e = TypedExpr::LocalGet { slot: self.slots[k], ty: self.tys[k].clone(), span: *span };
                return true;
            }
            TypedExpr::LocalGet { slot, .. } => return *slot != self.pair,
            TypedExpr::IndexSet { object, .. } if self.strict && !ctx.effects.hides_writes_to(object) => return false,
            TypedExpr::Function { .. } if self.strict => return false,
            TypedExpr::Call { func, args, .. } if self.strict => {
                // A library function given only numbers and strings cannot reach either list.
                let library = matches!(func.as_ref(), TypedExpr::LocalGet { slot, .. }
                    if ctx.import_fn_slots.get(slot).is_some_and(|(sym, _)| sym.starts_with("std_")));
                let plain = args.iter().all(|a| {
                    let ty = a.ty();
                    is_inline_scalar(&ty) || matches!(ty, Type::Str)
                });
                if !library || !plain {
                    return false;
                }
                return args.iter_mut().all(|a| self.rewrite(a, ctx));
            }
            TypedExpr::Block { stmts, .. } => self.split_destructures(stmts),
            TypedExpr::Function { captures, .. } if captures.iter().any(|c| c.outer_slot == self.pair) => {
                return self.rewrite_closure(e, ctx);
            }
            _ => {}
        }
        let mut ok = true;
        lin_check::typed_ir::for_each_child_mut(e, &mut |child| ok = ok && self.rewrite(child, ctx));
        ok
    }

    /// A function that captures the pair captures the components its body reads instead.
    fn rewrite_closure(&self, function: &mut TypedExpr, ctx: &LowerCtx) -> bool {
        let mut ok = true;
        lin_check::typed_ir::for_each_child_mut(function, &mut |child| ok = ok && self.rewrite(child, ctx));
        let read = [0, 1].map(|k| reads(function, self.slots[k]));
        if let TypedExpr::Function { captures, .. } = function {
            captures.retain(|c| c.outer_slot != self.pair);
            captures.extend((0..2).filter(|&k| read[k]).map(|k| Capture {
                name: String::new(),
                outer_slot: self.slots[k],
                is_mutable: false,
                ty: self.tys[k].clone(),
            }));
        }
        ok
    }

    /// `val [x, y] = pair` becomes `val x = pair[0]` and `val y = pair[1]`.
    fn split_destructures(&self, stmts: &mut Vec<TypedStmt>) {
        let mut out = Vec::with_capacity(stmts.len());
        for stmt in stmts.drain(..) {
            match stmt {
                TypedStmt::ArrayDestructure { ref value, ref elements, rest: None, span, .. }
                    if self.is_pair(value) && elements.iter().all(|(i, ..)| *i < 2) =>
                {
                    for (index, slot, ty) in elements {
                        out.push(TypedStmt::Val {
                            slot: *slot,
                            name: None,
                            value: TypedExpr::Index {
                                object: Box::new(value.clone()),
                                key: Box::new(TypedExpr::IntLit(*index as i64, Type::Int32, span)),
                                result_type: ty.clone(),
                                span,
                            },
                            ty: ty.clone(),
                            annotated: false,
                            span,
                        });
                    }
                }
                other => out.push(other),
            }
        }
        *stmts = out;
    }
}

/// Remove the names a body gives to a component and never reads, such as the `v` of `([k, v]) => k`.
fn drop_unused_names(body: &mut TypedExpr, components: [usize; 2]) {
    let TypedExpr::Block { stmts, expr, .. } = body else { return };
    let mut at = stmts.len();
    while at > 0 {
        at -= 1;
        let TypedStmt::Val { slot, value: TypedExpr::LocalGet { slot: from, .. }, .. } = &stmts[at] else { continue };
        if !components.contains(from) {
            continue;
        }
        let name = *slot;
        let span = expr.span();
        let mut rest = TypedExpr::Block { stmts: stmts.split_off(at + 1), expr: expr.clone(), ty: Type::Null, span };
        let used = reads(&mut rest, name);
        let TypedExpr::Block { stmts: rest, .. } = rest else { unreachable!("built as a block") };
        stmts.extend(rest);
        if !used {
            stmts.remove(at);
        }
    }
}

fn reads(e: &mut TypedExpr, slot: usize) -> bool {
    if matches!(e, TypedExpr::LocalGet { slot: s, .. } if *s == slot) {
        return true;
    }
    let mut found = false;
    lin_check::typed_ir::for_each_child_mut(e, &mut |child| found = found || reads(child, slot));
    found
}

impl ZipCallback {
    pub(crate) fn lower_lists(&self, builder: &mut FuncBuilder, ctx: &mut LowerCtx) -> ZipLoop {
        let a_elem_ty = combinator_read_elem_ty(&self.a, builder, ctx);
        let b_elem_ty = combinator_read_elem_ty(&self.b, builder, ctx);
        let (a_ty, b_ty) = (self.a.ty(), self.b.ty());
        let a = lower_expr(&self.a, builder, ctx);
        let b = lower_expr(&self.b, builder, ctx);
        let a_elem_ty = checked_elem_ty(a, &a_ty, a_elem_ty, builder);
        let b_elem_ty = checked_elem_ty(b, &b_ty, b_elem_ty, builder);
        let a_len = emit_iterable_len(a, &a_ty, builder);
        let b_len = emit_iterable_len(b, &b_ty, builder);
        let a_shorter = builder.alloc_temp(Type::Bool);
        builder.emit(Instruction::Binary {
            dst: a_shorter, op: BinOp::Lt, lhs: a_len, rhs: b_len, operand_ty: Type::Int64, ty: Type::Bool,
        });
        let take_a = builder.alloc_block("zip_len_a");
        let take_b = builder.alloc_block("zip_len_b");
        let done = builder.alloc_block("zip_len");
        builder.terminate(Terminator::CondJump { cond: a_shorter, then_block: take_a, else_block: take_b });
        builder.switch_to(take_a);
        builder.terminate(Terminator::Jump(done));
        builder.switch_to(take_b);
        builder.terminate(Terminator::Jump(done));
        builder.switch_to(done);
        let len = builder.alloc_temp(Type::Int64);
        builder.emit(Instruction::Phi { dst: len, ty: Type::Int64, incomings: vec![(a_len, take_a), (b_len, take_b)] });
        ZipLoop { a, a_ty, a_elem_ty, b, b_ty, b_elem_ty, len }
    }
}

impl ZipLoop {
    /// `b[i]`; `a[i]` is the loop's own element.
    pub(crate) fn b_elem(&self, i: Temp, builder: &mut FuncBuilder) -> Temp {
        LoopSource::Values(self.b).elem(&self.b_ty, &self.b_elem_ty, i, builder)
    }
}

/// The name a call's callee is known to the lowering by, for a library combinator.
pub(crate) fn callee(func: &TypedExpr, builder: &FuncBuilder, ctx: &LowerCtx) -> Option<String> {
    let TypedExpr::LocalGet { slot, .. } = func else { return None };
    if let Some(name) = ctx.combinator_spec_slots.get(slot) {
        return Some((*name).to_string());
    }
    if let Some(intrinsic) = builder.intrinsic_slots.get(slot) {
        return intrinsic.strip_prefix("lin_").map(str::to_string);
    }
    let (sym, _) = ctx.import_fn_slots.get(slot)?;
    let export = sym.split('$').next()?;
    if ctx.replaced_syms.contains(sym) {
        return None;
    }
    export.strip_prefix("std_iter_").or_else(|| export.strip_prefix("std_array_")).map(str::to_string)
}

/// Whether `func` is `std/object`'s `entries`.
fn is_entries(func: &TypedExpr, ctx: &LowerCtx) -> bool {
    matches!(func, TypedExpr::LocalGet { slot, .. } if ctx.entries_spec_slots.contains(slot))
        || other_library_callee(func, ctx).is_some_and(|sym| sym.split('$').next() == Some("std_object_entries"))
}

/// The map of `keys(m)` or `values(m)` over a typed map whose keys or values a loop can read one at a
/// time, and whether it is the keys.
pub(crate) fn map_walk_source<'a>(e: &'a TypedExpr, ctx: &LowerCtx) -> Option<(&'a TypedExpr, bool)> {
    let TypedExpr::Call { func, args, partial: false, .. } = e else { return None };
    if let Some(map) = values_map_arg(func, args, ctx) {
        return Some((map, false));
    }
    let is_keys = matches!(func.as_ref(), TypedExpr::LocalGet { slot, .. } if ctx.keys_spec_slots.contains(slot))
        || other_library_callee(func, ctx).is_some_and(|sym| sym.split('$').next() == Some("std_object_keys"));
    let [map] = args.as_slice() else { return None };
    let Type::Map { key, .. } = map.ty() else { return None };
    (is_keys && (key.is_integer() || *key == Type::Str)).then_some((map, true))
}

/// `length(keys(m))`, and of `values(m)` or `entries(m)`: the map's length, without making the list.
pub(crate) fn lower_map_list_length(
    func: &TypedExpr,
    args: &[TypedExpr],
    result_type: &Type,
    builder: &mut FuncBuilder,
    ctx: &mut LowerCtx,
) -> Option<Temp> {
    let [list] = args else { return None };
    if callee(func, builder, ctx).as_deref() != Some("length") || *result_type != Type::Int32 {
        return None;
    }
    let TypedExpr::Call { func: lister, args: maps, partial: false, .. } = peel_combinator_coerce(list, builder, ctx) else {
        return None;
    };
    let map = match values_map_arg(lister, maps, ctx) {
        Some(map) => map,
        None => {
            let [map] = maps.as_slice() else { return None };
            let is_keys = matches!(lister.as_ref(), TypedExpr::LocalGet { slot, .. } if ctx.keys_spec_slots.contains(slot))
                || other_library_callee(lister, ctx).is_some_and(|sym| sym.split('$').next() == Some("std_object_keys"));
            (is_keys || is_entries(lister, ctx)).then_some(map)?
        }
    };
    if !matches!(map.ty(), Type::Map { .. }) {
        return None;
    }
    let map = lower_expr(map, builder, ctx);
    let len = LoopSource::MapWalk { map, keys: true }.len(&Type::Null, builder);
    let dst = builder.alloc_temp(Type::Int32);
    builder.emit(Instruction::Coerce { dst, src: len, from_ty: Type::Int64, to_ty: Type::Int32 });
    Some(dst)
}

/// `keys(m)[i]` over a String-keyed map, read from the map without building the list of its keys.
pub(crate) fn lower_key_at(
    object: &TypedExpr,
    key: &TypedExpr,
    result_type: &Type,
    builder: &mut FuncBuilder,
    ctx: &mut LowerCtx,
) -> Option<Temp> {
    let (map, true) = map_walk_source(object, ctx)? else { return None };
    let string_keys = matches!(map.ty(), Type::Map { key, .. } if *key == Type::Str);
    let index_ty = key.ty();
    if !string_keys || *result_type != Type::Str || !index_ty.is_integer() || index_ty == Type::UInt64 {
        return None;
    }
    let map = lower_expr(map, builder, ctx);
    let at = lower_expr(key, builder, ctx);
    let wide = builder.alloc_temp(Type::Int64);
    builder.emit(Instruction::Coerce { dst: wide, src: at, from_ty: index_ty, to_ty: Type::Int64 });
    let dst = builder.alloc_temp(Type::Str);
    builder.emit(Instruction::Call {
        dst,
        callee: CallTarget::Named("lin_map_key_at".to_string()),
        args: vec![map, wide],
        ret_ty: Type::Str,
    });
    Some(dst)
}

fn values_map_arg<'a>(func: &TypedExpr, args: &'a [TypedExpr], ctx: &LowerCtx) -> Option<&'a TypedExpr> {
    let is_values = matches!(func, TypedExpr::LocalGet { slot, .. } if ctx.values_spec_slots.contains(slot))
        || other_library_callee(func, ctx).is_some_and(|sym| sym.split('$').next() == Some("std_object_values"));
    let [map] = args else { return None };
    (is_values && matches!(map.ty(), Type::Map { .. })).then_some(map)
}

/// The list `values(m)` of a map with union values, copied in the runtime: its slots are tagged, as
/// the library function's pushes would leave them, without a box per value on the way. The list's own
/// element type has to be a union too: a map of a recursive record names it in its value type, while
/// the list of it packs the record.
pub(crate) fn lower_union_map_values(
    func: &TypedExpr,
    args: &[TypedExpr],
    result_type: &Type,
    builder: &mut FuncBuilder,
    ctx: &mut LowerCtx,
) -> Option<Temp> {
    let map = values_map_arg(func, args, ctx)?;
    if !matches!(map.ty(), Type::Map { value, .. } if is_union_ty(&value))
        || !matches!(result_type, Type::Array(elem) if is_union_ty(elem))
    {
        return None;
    }
    let map = lower_expr(map, builder, ctx);
    let dst = builder.alloc_temp(result_type.clone());
    builder.emit(Instruction::Call {
        dst,
        callee: CallTarget::Named("lin_map_values".to_string()),
        args: vec![map],
        ret_ty: result_type.clone(),
    });
    Some(dst)
}

/// For a chain `func(args)` over `keys(m)` or `values(m)`: record whether its loop may read `m` as it goes, which
/// is when no callback can write a map, since the list is what the map held when it was made.
pub(crate) fn mark_map_walk(func: &TypedExpr, args: &[TypedExpr], builder: &FuncBuilder, ctx: &mut LowerCtx) {
    let Some(name) = callee(func, builder, ctx) else { return };
    if !matches!(name.as_str(), "for" | "map" | "filter" | "reduce" | "some" | "every" | "find" | "while") {
        return;
    }
    if let Some(list) = args.first() {
        mark_map_walk_chain(list, args.iter().skip(1).collect(), builder, ctx);
    }
}

/// The list `e` reverses, when `e` is a call of `std/array`'s `reverse` on one.
pub(crate) fn reversed_list<'a>(e: &'a TypedExpr, ctx: &LowerCtx) -> Option<&'a TypedExpr> {
    let TypedExpr::Call { func, args, partial: false, .. } = e else { return None };
    let TypedExpr::LocalGet { slot, .. } = func.as_ref() else { return None };
    let is_reverse = ctx.reverse_spec_slots.contains(slot)
        || ctx.import_fn_slots.get(slot).is_some_and(|(sym, _)| {
            sym.split('$').next() == Some("std_array_reverse") && !ctx.replaced_syms.contains(sym)
        });
    let [list] = args.as_slice() else { return None };
    (is_reverse && matches!(list.ty(), Type::Array(_))).then_some(list)
}

/// Let a walk that may stop early read `reverse(list)` out of `list`, when what it runs writes no list.
/// For a search, the intrinsic that walks it is returned: called through the library function, the
/// list would be bound first, and so built.
pub(crate) fn mark_reversed_walk(
    func: &TypedExpr,
    args: &[TypedExpr],
    builder: &FuncBuilder,
    ctx: &mut LowerCtx,
) -> Option<&'static str> {
    let name = callee(func, builder, ctx)?;
    let [source, callback] = args else { return None };
    if !matches!(name.as_str(), "some" | "every" | "find" | "while")
        || !matches!(callback, TypedExpr::Function { .. })
        || reversed_list(source, ctx).is_none()
        // A search of a number list skips whole blocks of a list in order, which is worth the copy.
        || (name != "while" && matches!(source.ty(), Type::Array(elem) if FlatElemKind::from_type(&elem).is_some()))
        || terminal_effects(callback, &[], builder, ctx).writes_lists()
    {
        return None;
    }
    ctx.reversed_walks.insert(source.span());
    match name.as_str() {
        "find" => Some("lin_find"),
        "some" => Some("lin_some"),
        "every" => Some("lin_every"),
        _ => None,
    }
}

/// What `run` finds while the loop over `map` runs: writes to private maps other than `map` itself
/// cannot change what the walk reads.
fn apart_from_private_maps<T>(map: &TypedExpr, ctx: &mut LowerCtx, run: impl FnOnce(&mut LowerCtx) -> T) -> T {
    let mut walked = map;
    while let TypedExpr::Coerce { expr, .. } = walked {
        walked = expr;
    }
    let walked = match walked {
        TypedExpr::LocalGet { slot, .. } => Some(*slot),
        _ => None,
    };
    EffectIndex::apart_from_private_maps(ctx, walked, run)
}

/// [`mark_map_walk`] for the list a loop walks, `callbacks` being what that loop runs itself.
pub(crate) fn mark_map_walk_chain<'a>(
    list: &'a TypedExpr,
    mut callbacks: Vec<&'a TypedExpr>,
    builder: &FuncBuilder,
    ctx: &mut LowerCtx,
) {
    let mut cur = peel_combinator_coerce(list, builder, ctx);
    while let Some(found) = link(cur, builder, ctx) {
        callbacks.push(&found.args[1]);
        cur = peel_combinator_coerce(&found.args[0], builder, ctx);
    }
    let Some((map, _)) = map_walk_source(cur, ctx) else { return };
    let writes = apart_from_private_maps(map, ctx, |ctx| {
        callbacks.into_iter().any(|arg| match arg.ty() {
            Type::Function { .. } => terminal_effects(arg, &[], builder, ctx).writes_maps(),
            _ => ctx.effects.of_body(&[], arg).writes_maps(),
        })
    });
    if writes {
        ctx.map_walks.remove(&cur.span());
    } else {
        ctx.map_walks.insert(cur.span());
    }
}

/// The symbol of a standard library export outside `std/iter` and `std/array`, such as `join`.
fn other_library_callee(func: &TypedExpr, ctx: &LowerCtx) -> Option<String> {
    let TypedExpr::LocalGet { slot, .. } = func else { return None };
    let (sym, _) = ctx.import_fn_slots.get(slot)?;
    (sym.starts_with("std_") && !ctx.replaced_syms.contains(sym)).then(|| sym.clone())
}

/// [`peel_combinator_coerce`], also unwrapping `zip`. Over records it is the type-erased `zip`, whose
/// list of erased pairs is converted to the list of record pairs the chain reads.
fn peel_receiver<'a>(e: &'a TypedExpr, builder: &FuncBuilder, ctx: &LowerCtx) -> &'a TypedExpr {
    if let TypedExpr::Coerce { expr: inner, from: Type::Array(_), to: Type::Array(_), .. } = e {
        if matches!(inner.as_ref(), TypedExpr::Call { func, .. } if callee(func, builder, ctx).as_deref() == Some("zip")) {
            return inner;
        }
    }
    peel_combinator_coerce(e, builder, ctx)
}

/// A `map` or `filter` call of a rewritten chain: its parts, and whether it is a `map`.
struct Link<'a> {
    func: &'a TypedExpr,
    args: &'a [TypedExpr],
    result_type: &'a Type,
    is_map: bool,
}

fn link<'a>(e: &'a TypedExpr, builder: &FuncBuilder, ctx: &LowerCtx) -> Option<Link<'a>> {
    let TypedExpr::Call { func, args, result_type, partial: false, .. } = e else { return None };
    let name = callee(func, builder, ctx)?;
    let is_map = name == "map";
    ((is_map || name == "filter") && args.len() == 2).then_some(Link { func, args, result_type, is_map })
}

/// The call `func(args)` rewritten to read two zipped lists by position, when its first argument is
/// a chain over `zip(a, b)`, or it is a `zipWith`, and no pair is needed as a value.
pub(crate) fn rewrite_zip_chain(
    func: &TypedExpr,
    args: &[TypedExpr],
    result_type: &Type,
    span: lin_common::Span,
    builder: &mut FuncBuilder,
    ctx: &mut LowerCtx,
) -> Option<TypedExpr> {
    // Only a library call is rewritten: a call of the module's own functions may be a tail call.
    let name = callee(func, builder, ctx).or_else(|| other_library_callee(func, ctx))?;
    if name == "zipWith" {
        return rewrite_zip_with(args, result_type, span, builder, ctx);
    }
    if args.len() == 2 && is_entries(func, ctx) {
        return rewrite_entries_each(args, result_type, span, builder, ctx);
    }
    let mut base = peel_receiver(args.first()?, builder, ctx);
    while let Some(found) = link(base, builder, ctx) {
        base = peel_receiver(&found.args[0], builder, ctx);
    }
    let TypedExpr::Call { func: pairs, args: sources, result_type: pairs_ty, partial: false, .. } = base else { return None };
    let source = match sources.as_slice() {
        [a, b] if callee(pairs, builder, ctx).as_deref() == Some("zip") => Source::Lists(a, b),
        [m] if is_entries(pairs, ctx) && matches!(m.ty(), Type::Map { .. }) => Source::Entries(m),
        _ => return None,
    };
    let elems = match (&source, pairs_ty) {
        (Source::Lists(a, b), _) => match (a.ty(), b.ty()) {
            (Type::Array(a_elem), Type::Array(b_elem)) => [*a_elem, *b_elem],
            _ => return None,
        },
        (Source::Entries(_), Type::Array(pair)) => match pair.as_ref() {
            Type::FixedArray(components) => <[Type; 2]>::try_from(components.clone()).ok()?,
            _ => return None,
        },
        _ => return None,
    };
    let written = |effects: Effects| match source {
        Source::Lists(..) => effects.writes_lists(),
        Source::Entries(_) => effects.writes_maps(),
    };
    // The links from the outermost in, and the ending that takes the chain's list, if any.
    let outer = TypedExpr::Call {
        func: Box::new(func.clone()),
        args: args.to_vec(),
        result_type: result_type.clone(),
        is_tail: false,
        partial: false,
        span,
    };
    let mut links = Vec::new();
    let ending = link(&outer, builder, ctx).is_none();
    let mut cur = if ending { peel_receiver(&args[0], builder, ctx) } else { &outer };
    while let Some(found) = link(cur, builder, ctx) {
        cur = peel_receiver(&found.args[0], builder, ctx);
        links.push(found);
    }
    links.reverse();
    let first_map = links.iter().position(|l| l.is_map);
    // A lone `map`, `reduce` or `for` over `zip` that [`match_zip_callback`] takes has its own loop.
    let lone = match name.as_str() {
        "map" if !ending && links.len() == 1 => Some((&links[0].args[0], &links[0].args[1], 0)),
        "for" if links.is_empty() => args.get(1).map(|f| (&args[0], f, 0)),
        "reduce" if links.is_empty() => args.get(2).map(|f| (&args[0], f, 1)),
        _ => None,
    };
    if lone.is_some_and(|(receiver, f, at)| match_zip_callback(receiver, f, at, builder, ctx).is_some()) {
        return None;
    }
    // The ending sees the pairs when no `map` comes before it.
    let ending_takes_pairs = ending && first_map.is_none();
    let callback_at = match name.as_str() {
        "reduce" => Some(2),
        "for" | "some" | "every" | "while" => Some(1),
        _ => None,
    };
    if ending_takes_pairs && callback_at.is_none() && name != "length" {
        return None;
    }
    if !ending && first_map.is_none() {
        return None;
    }
    if links.is_empty() && !ending {
        return None;
    }
    let pair_links = first_map.map_or(links.len(), |k| k + 1);
    let any_written = |ctx: &mut LowerCtx| {
        if links.iter().any(|l| written(terminal_effects(&l.args[1], &[], builder, ctx))) {
            return true;
        }
        // The pairs are built before the ending's other arguments are evaluated.
        args.iter().skip(1).filter(|_| ending).any(|arg| {
            written(match arg.ty() {
                Type::Function { .. } => terminal_effects(arg, &[], builder, ctx),
                _ => ctx.effects.of_body(&[], arg),
            })
        })
    };
    let refused = match source {
        Source::Lists(..) => any_written(ctx),
        Source::Entries(map) => apart_from_private_maps(map, ctx, any_written),
    };
    if refused {
        return None;
    }
    let zipped = match source {
        Source::Lists(a, b) => {
            let [a_elem, b_elem] = elems;
            Zipped::new(a, b, a_elem, b_elem, span, builder, ctx)
        }
        Source::Entries(map) => Zipped::entries(map, elems, span, ctx),
    };
    let mut chain = zipped.positions(builder, ctx);
    for (i, l) in links.iter().enumerate() {
        let (func, callback, result_type) = if i < pair_links {
            let callback = zipped.take_positions(&l.args[1], 0, builder, ctx)?;
            let intrinsic = if l.is_map { "lin_map" } else { "lin_filter" };
            let result = if l.is_map { l.result_type.clone() } else { Type::Array(Box::new(Type::Int32)) };
            (intrinsic_ref(intrinsic, span, builder, ctx), callback, result)
        } else {
            (l.func.clone(), l.args[1].clone(), l.result_type.clone())
        };
        chain = call(func, vec![chain, callback], result_type, span);
    }
    let body = if ending {
        let mut args = args.to_vec();
        args[0] = chain;
        let func = if ending_takes_pairs {
            if let Some(at) = callback_at {
                args[at] = zipped.take_positions(&args[at], at - 1, builder, ctx)?;
            }
            intrinsic_ref(&format!("lin_{name}"), span, builder, ctx)
        } else {
            func.clone()
        };
        call(func, args, result_type.clone(), span)
    } else {
        chain
    };
    Some(zipped.bind(body, result_type))
}

/// `entries(m, f)` as `f` run over the positions of a typed map's entries. The library function lists
/// the keys first and looks each value up as it goes, which differs only if `f` writes a map.
fn rewrite_entries_each(
    args: &[TypedExpr],
    result_type: &Type,
    span: lin_common::Span,
    builder: &mut FuncBuilder,
    ctx: &mut LowerCtx,
) -> Option<TypedExpr> {
    let [map, f] = args else { return None };
    if !matches!(map.ty(), Type::Map { .. }) {
        return None;
    }
    let Type::Function { params, .. } = f.ty() else { return None };
    let [Type::FixedArray(components)] = params.as_slice() else { return None };
    let elems = <[Type; 2]>::try_from(components.clone()).ok()?;
    if apart_from_private_maps(map, ctx, |ctx| terminal_effects(f, &[], builder, ctx).writes_maps()) {
        return None;
    }
    let zipped = Zipped::entries(map, elems, span, ctx);
    let callback = zipped.take_positions(f, 0, builder, ctx)?;
    let positions = zipped.positions(builder, ctx);
    let each = intrinsic_ref("lin_for", span, builder, ctx);
    Some(zipped.bind(call(each, vec![positions, callback], result_type.clone(), span), result_type))
}

/// `at(list, index, default)` as the plain read it is: a negative index counts from the end, and one
/// outside the list gives `default`, or null. An element that would be boxed to join that null is read
/// by the runtime as one value, which can go into stack storage.
pub(crate) fn rewrite_at(
    func: &TypedExpr,
    args: &[TypedExpr],
    result_type: &Type,
    span: lin_common::Span,
    builder: &mut FuncBuilder,
    ctx: &mut LowerCtx,
) -> Option<TypedExpr> {
    let (list, index, default) = match args {
        [list, index] => (list, index, None),
        [list, index, default] => (list, index, Some(default)),
        _ => return None,
    };
    let Type::Array(elem) = list.ty() else { return None };
    if !is_at(func, ctx) || index.ty() != Type::Int32 {
        return None;
    }
    if default.is_none() && is_boxed_optional(result_type) {
        return None;
    }
    let mut stmts = Vec::new();
    let mut bind = |value: TypedExpr, ctx: &mut LowerCtx| {
        let (slot, ty) = (ctx.fresh_slot(), value.ty());
        stmts.push(TypedStmt::Val { slot, name: None, value, ty: ty.clone(), annotated: false, span });
        TypedExpr::LocalGet { slot, ty, span }
    };
    let list = bind(list.clone(), ctx);
    let index = bind(index.clone(), ctx);
    let default = match default {
        Some(default) => bind(default.clone(), ctx),
        None => TypedExpr::NullLit(span),
    };
    let binary = |left: TypedExpr, op, right: TypedExpr, result_type: Type| TypedExpr::BinaryOp {
        left: Box::new(left),
        op,
        right: Box::new(right),
        result_type,
        span,
    };
    let number = |n| TypedExpr::IntLit(n, Type::Int32, span);
    let choose = |cond: TypedExpr, then_br: TypedExpr, else_br: TypedExpr, result_type: Type| TypedExpr::If {
        cond: Box::new(cond),
        then_br: Box::new(then_br),
        else_br: Box::new(else_br),
        result_type,
        span,
    };
    use lin_parse::ast::BinOp;
    let length = intrinsic_ref("lin_length", span, builder, ctx);
    let length = bind(call(length, vec![list.clone()], Type::Int32, span), ctx);
    let from_end = binary(length.clone(), BinOp::Add, index.clone(), Type::Int32);
    let at = bind(choose(binary(index.clone(), BinOp::Lt, number(0), Type::Bool), from_end, index, Type::Int32), ctx);
    let inside = binary(
        binary(at.clone(), BinOp::GtEq, number(0), Type::Bool),
        BinOp::And,
        binary(at.clone(), BinOp::Lt, length, Type::Bool),
        Type::Bool,
    );
    let read = TypedExpr::Index { object: Box::new(list), key: Box::new(at), result_type: (*elem).clone(), span };
    let body = choose(inside, read, default, result_type.clone());
    Some(TypedExpr::Block { stmts, expr: Box::new(body), ty: result_type.clone(), span })
}

/// [`rewrite_at`]'s remaining case: `at(list, index)` whose result is a box.
pub(crate) fn lower_boxed_at(
    func: &TypedExpr,
    args: &[TypedExpr],
    result_type: &Type,
    builder: &mut FuncBuilder,
    ctx: &mut LowerCtx,
) -> Option<Temp> {
    let [list, index] = args else { return None };
    let boxed = matches!(list.ty(), Type::Array(_)) && is_boxed_optional(result_type);
    if !boxed || index.ty() != Type::Int32 || !is_at(func, ctx) {
        return None;
    }
    let list = lower_expr(list, builder, ctx);
    let at = lower_expr(index, builder, ctx);
    let at = coerce_arg_to_param_repr(at, &Type::Int32, &Type::Int64, builder);
    let dst = builder.alloc_temp(result_type.clone());
    builder.emit(Instruction::Call {
        dst,
        callee: CallTarget::Named("lin_array_at".to_string()),
        args: vec![list, at],
        ret_ty: result_type.clone(),
    });
    Some(dst)
}

/// Whether a value of the `T | Null` type `ty` is held as a box, rather than as the bare pointer or
/// scalar that one record, sum type or number is.
fn is_boxed_optional(ty: &Type) -> bool {
    let Type::Union(members) = ty else { return false };
    let present: Vec<Type> = members.iter().filter(|m| **m != Type::Null).cloned().collect();
    match present.as_slice() {
        [Type::Str | Type::Array(_)] => true,
        [_] | [] => false,
        _ => {
            Type::nullable_record_fields(ty).is_none()
                && !Type::sum_type_eligible(ty)
                && !Type::sum_type_eligible(&Type::Union(present))
        }
    }
}

fn is_at(func: &TypedExpr, ctx: &LowerCtx) -> bool {
    matches!(func, TypedExpr::LocalGet { slot, .. } if ctx.at_spec_slots.contains(slot))
        || other_library_callee(func, ctx).is_some_and(|sym| sym.split('$').next() == Some("std_array_at"))
}

/// `zipWith(a, b, f)` as a `map` over the positions of the shorter list.
fn rewrite_zip_with(
    args: &[TypedExpr],
    result_type: &Type,
    span: lin_common::Span,
    builder: &mut FuncBuilder,
    ctx: &mut LowerCtx,
) -> Option<TypedExpr> {
    let [a, b, f] = args else { return None };
    let (Type::Array(a_elem), Type::Array(b_elem)) = (a.ty(), b.ty()) else { return None };
    let Type::Function { params, ret, .. } = f.ty() else { return None };
    let Type::Array(mapped) = result_type else { return None };
    if params.as_slice() != [(*a_elem).clone(), (*b_elem).clone()] || *ret != **mapped {
        return None;
    }
    let read = [ctx.fresh_slot(), ctx.fresh_slot()];
    // A function that was lifted out of the call is called; the call is direct.
    let body = TypedExpr::Call {
        func: Box::new(f.clone()),
        args: (0..2).map(|k| TypedExpr::LocalGet { slot: read[k], ty: params[k].clone(), span }).collect(),
        result_type: (*ret).clone(),
        is_tail: false,
        partial: false,
        span,
    };
    let param = |k: usize| TypedParam { slot: read[k], name: String::new(), ty: params[k].clone(), default: None };
    let effects = ctx.effects.of_body(&[param(0), param(1)], &body);
    if effects.writes_lists() {
        return None;
    }
    let zipped = Zipped::new(a, b, *a_elem, *b_elem, span, builder, ctx);
    let position = zipped.position(ctx);
    let callback = zipped.callback(vec![position.clone()], &position, read, body, &ret, &[], 0, builder, ctx);
    let positions = zipped.positions(builder, ctx);
    let map = intrinsic_ref("lin_map", span, builder, ctx);
    Some(zipped.bind(call(map, vec![positions, callback], result_type.clone(), span), result_type))
}

fn call(func: TypedExpr, args: Vec<TypedExpr>, result_type: Type, span: lin_common::Span) -> TypedExpr {
    TypedExpr::Call { func: Box::new(func), args, result_type, is_tail: false, partial: false, span }
}

pub(crate) fn intrinsic_ref(name: &str, span: lin_common::Span, builder: &mut FuncBuilder, ctx: &mut LowerCtx) -> TypedExpr {
    let slot = ctx.fresh_slot();
    builder.intrinsic_slots.insert(slot, name.to_string());
    TypedExpr::LocalGet { slot, ty: Type::Null, span }
}

/// What a chain of pairs reads.
#[derive(Clone, Copy)]
enum Source<'a> {
    Lists(&'a TypedExpr, &'a TypedExpr),
    Entries(&'a TypedExpr),
}

/// The two lists or the map of a rewritten chain, each bound once before anything else runs.
struct Zipped {
    /// The two zipped lists, or the one map twice.
    lists: [TypedExpr; 2],
    entries: bool,
    /// The side is read from the end of its list: it was `reverse(list)`.
    reversed: [bool; 2],
    slots: [usize; 2],
    elems: [Type; 2],
    span: lin_common::Span,
}

impl Zipped {
    #[allow(clippy::too_many_arguments)]
    fn new(
        a: &TypedExpr,
        b: &TypedExpr,
        a_elem: Type,
        b_elem: Type,
        span: lin_common::Span,
        builder: &FuncBuilder,
        ctx: &mut LowerCtx,
    ) -> Self {
        // Reading a list in place of its reversed copy is the same only if nothing can run between
        // the copy and the reads, so both sides must be names or reverses of names.
        let named = |e: &TypedExpr| matches!(e, TypedExpr::LocalGet { .. });
        let reverse_of = |e: &TypedExpr| {
            let TypedExpr::Call { func, args, partial: false, .. } = peel_combinator_coerce(e, builder, ctx) else { return None };
            let [list] = args.as_slice() else { return None };
            (callee(func, builder, ctx).as_deref() == Some("reverse") && named(list) && list.ty() == e.ty()).then(|| list.clone())
        };
        let sides = [a, b].map(|e| (e, reverse_of(e)));
        let in_place = sides.iter().all(|(e, source)| source.is_some() || named(e));
        let reversed = [0, 1].map(|k| in_place && sides[k].1.is_some());
        let lists = sides.map(|(e, source)| source.filter(|_| in_place).unwrap_or_else(|| e.clone()));
        Zipped { lists, entries: false, reversed, slots: [ctx.fresh_slot(), ctx.fresh_slot()], elems: [a_elem, b_elem], span }
    }

    fn entries(map: &TypedExpr, elems: [Type; 2], span: lin_common::Span, ctx: &mut LowerCtx) -> Self {
        let slot = ctx.fresh_slot();
        Zipped { lists: [map.clone(), map.clone()], entries: true, reversed: [false; 2], slots: [slot, slot], elems, span }
    }

    fn list(&self, k: usize) -> TypedExpr {
        TypedExpr::LocalGet { slot: self.slots[k], ty: self.lists[k].ty(), span: self.span }
    }

    fn position(&self, ctx: &mut LowerCtx) -> TypedParam {
        TypedParam { slot: ctx.fresh_slot(), name: String::new(), ty: Type::Int32, default: None }
    }

    /// The index in list `k` of the pair at the position in `slot`.
    fn key(&self, k: usize, slot: usize, builder: &mut FuncBuilder, ctx: &mut LowerCtx) -> TypedExpr {
        let span = self.span;
        let position = TypedExpr::LocalGet { slot, ty: Type::Int32, span };
        if !self.reversed[k] {
            return position;
        }
        let sub = |left: TypedExpr, right: TypedExpr| TypedExpr::BinaryOp {
            left: Box::new(left),
            op: lin_parse::ast::BinOp::Sub,
            right: Box::new(right),
            result_type: Type::Int32,
            span,
        };
        let length = intrinsic_ref("lin_length", span, builder, ctx);
        let len = call(length, vec![self.list(k)], Type::Int32, span);
        sub(sub(len, TypedExpr::IntLit(1, Type::Int32, span)), position)
    }

    /// `range(0, n)` for the shorter of the two lengths.
    fn positions(&self, builder: &mut FuncBuilder, ctx: &mut LowerCtx) -> TypedExpr {
        let span = self.span;
        let length = intrinsic_ref("lin_length", span, builder, ctx);
        let len = |k: usize| call(length.clone(), vec![self.list(k)], Type::Int32, span);
        let shorter = if self.entries { len(0) } else { TypedExpr::If {
            cond: Box::new(TypedExpr::BinaryOp {
                left: Box::new(len(0)),
                op: lin_parse::ast::BinOp::Lt,
                right: Box::new(len(1)),
                result_type: Type::Bool,
                span,
            }),
            then_br: Box::new(len(0)),
            else_br: Box::new(len(1)),
            result_type: Type::Int32,
            span,
        } };
        let range = intrinsic_ref("lin_range", span, builder, ctx);
        call(range, vec![TypedExpr::IntLit(0, Type::Int32, span), shorter], Type::Array(Box::new(Type::Int32)), span)
    }

    /// A callback over pairs, at parameter `at`, as one over positions.
    fn take_positions(&self, callback: &TypedExpr, at: usize, builder: &mut FuncBuilder, ctx: &mut LowerCtx) -> Option<TypedExpr> {
        let TypedExpr::Function { params, body, ret_type, captures, lambda_id, .. } = callback else { return None };
        let pair = params.get(at)?;
        let Type::FixedArray(components) = &pair.ty else { return None };
        if components.as_slice() != self.elems {
            return None;
        }
        let read = [ctx.fresh_slot(), ctx.fresh_slot()];
        let split = PairSplit { pair: pair.slot, slots: read, tys: self.elems.clone(), strict: false };
        let mut body = (**body).clone();
        if !split.rewrite(&mut body, ctx) {
            return None;
        }
        if self.entries {
            drop_unused_names(&mut body, read);
        }
        let position = self.position(ctx);
        let mut params = params.to_vec();
        params[at] = position.clone();
        Some(self.callback(params, &position, read, body, ret_type, captures, *lambda_id, builder, ctx))
    }

    /// `params => { val x = a[position]; val y = b[position]; body }`.
    #[allow(clippy::too_many_arguments)]
    fn callback(
        &self,
        params: Vec<TypedParam>,
        position: &TypedParam,
        read: [usize; 2],
        body: TypedExpr,
        ret_type: &Type,
        captures: &[Capture],
        lambda_id: u32,
        builder: &mut FuncBuilder,
        ctx: &mut LowerCtx,
    ) -> TypedExpr {
        let span = self.span;
        let mut body = body;
        let stmts = (0..2)
            .filter(|&k| !self.entries || reads(&mut body, read[k]))
            .collect::<Vec<_>>()
            .into_iter()
            .map(|k| TypedStmt::Val {
                slot: read[k],
                name: None,
                value: self.read(k, position.slot, builder, ctx),
                ty: self.elems[k].clone(),
                annotated: false,
                span,
            })
            .collect();
        let mut captures = captures.to_vec();
        captures.extend((0..if self.entries { 1 } else { 2 }).map(|k| Capture {
            name: String::new(),
            outer_slot: self.slots[k],
            is_mutable: false,
            ty: self.lists[k].ty(),
        }));
        TypedExpr::Function {
            thread_bound: false,
            name: None,
            params,
            body: Box::new(TypedExpr::Block { stmts, expr: Box::new(body), ty: ret_type.clone(), span }),
            ret_type: ret_type.clone(),
            captures,
            span,
            lambda_id,
        }
    }

    /// Component `k` of the pair at the position in `slot`.
    fn read(&self, k: usize, slot: usize, builder: &mut FuncBuilder, ctx: &mut LowerCtx) -> TypedExpr {
        let span = self.span;
        let key = self.key(k, slot, builder, ctx);
        let result_type = self.elems[k].clone();
        if !self.entries {
            return TypedExpr::Index { object: Box::new(self.list(k)), key: Box::new(key), result_type, span };
        }
        let read = intrinsic_ref(["lin_map_entry_key", "lin_map_entry_value"][k], span, builder, ctx);
        call(read, vec![self.list(k), key], result_type, span)
    }

    fn bind(self, body: TypedExpr, ty: &Type) -> TypedExpr {
        let span = self.span;
        let count = if self.entries { 1 } else { 2 };
        let stmts = self
            .lists
            .into_iter()
            .zip(self.slots)
            .take(count)
            .map(|(value, slot)| TypedStmt::Val { slot, name: None, ty: value.ty(), value, annotated: false, span })
            .collect();
        TypedExpr::Block { stmts, expr: Box::new(body), ty: ty.clone(), span }
    }
}
