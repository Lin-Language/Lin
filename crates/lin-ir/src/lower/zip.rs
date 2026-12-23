//! `zip(a, b)` consumed pair by pair: the two lists are read directly and no pair or pair list is
//! built. A lone `map`, `reduce` or `for` walks them itself; a longer chain, a search and `zipWith`
//! are rewritten to the same chain over the positions of the shorter list, which then fuses as any
//! chain over a `range` does.
//!
//! Sound only when a pair is used as nothing but `pair[0]` and `pair[1]` and no callback can write
//! a list, since the elements are then read as the loop reaches them rather than all before the
//! first call.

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
    let receiver = peel_combinator_coerce(receiver, builder, ctx);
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
            TypedExpr::IndexSet { .. } | TypedExpr::Function { .. } if self.strict => return false,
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
            _ => {}
        }
        let mut ok = true;
        lin_check::typed_ir::for_each_child_mut(e, &mut |child| ok = ok && self.rewrite(child, ctx));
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
fn callee(func: &TypedExpr, builder: &FuncBuilder, ctx: &LowerCtx) -> Option<String> {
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
    let name = callee(func, builder, ctx);
    if name.as_deref() == Some("zipWith") {
        return rewrite_zip_with(args, result_type, span, builder, ctx);
    }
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
    let mut cur = if ending { peel_combinator_coerce(args.first()?, builder, ctx) } else { &outer };
    while let Some(found) = link(cur, builder, ctx) {
        cur = peel_combinator_coerce(&found.args[0], builder, ctx);
        links.push(found);
    }
    links.reverse();
    let TypedExpr::Call { func: zip, args: lists, partial: false, .. } = cur else { return None };
    let [a, b] = lists.as_slice() else { return None };
    if callee(zip, builder, ctx).as_deref() != Some("zip") {
        return None;
    }
    let (Type::Array(a_elem), Type::Array(b_elem)) = (a.ty(), b.ty()) else { return None };
    let first_map = links.iter().position(|l| l.is_map);
    // A lone `map`, `reduce` or `for` over `zip` has its own loop.
    if links.is_empty() && matches!(name.as_deref(), Some("reduce" | "for")) || !ending && links.len() == 1 && first_map == Some(0) {
        return None;
    }
    // The ending sees the pairs when no `map` comes before it.
    let ending_takes_pairs = ending && first_map.is_none();
    let callback_at = match name.as_deref() {
        Some("reduce") => Some(2),
        Some("for" | "some" | "every" | "while") => Some(1),
        _ => None,
    };
    if ending_takes_pairs && callback_at.is_none() && name.as_deref() != Some("length") {
        return None;
    }
    if !ending && first_map.is_none() {
        return None;
    }
    if links.is_empty() && !ending {
        return None;
    }
    let pair_links = first_map.map_or(links.len(), |k| k + 1);
    let callbacks = links.iter().map(|l| &l.args[1]).chain(args.iter().skip(1).filter(|_| ending));
    for callback in callbacks {
        if terminal_effects(callback, &[], builder, ctx).writes_lists() {
            return None;
        }
    }

    let zipped = Zipped::new(a, b, *a_elem, *b_elem, span, ctx);
    let mut chain = zipped.positions(builder, ctx);
    for (i, l) in links.iter().enumerate() {
        let (func, callback, result_type) = if i < pair_links {
            let callback = zipped.take_positions(&l.args[1], 0, ctx)?;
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
                args[at] = zipped.take_positions(&args[at], at - 1, ctx)?;
            }
            intrinsic_ref(&format!("lin_{}", name?), span, builder, ctx)
        } else {
            func.clone()
        };
        call(func, args, result_type.clone(), span)
    } else {
        chain
    };
    Some(zipped.bind(body, result_type))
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
    let TypedExpr::Function { params, body, ret_type, captures, lambda_id, .. } = f else { return None };
    let [x, y] = params.as_slice() else { return None };
    if x.ty != *a_elem || y.ty != *b_elem || terminal_effects(f, &[], builder, ctx).writes_lists() {
        return None;
    }
    let zipped = Zipped::new(a, b, *a_elem, *b_elem, span, ctx);
    let position = zipped.position(ctx);
    let callback = zipped.callback(vec![position.clone()], &position, [x.slot, y.slot], (**body).clone(), ret_type, captures, *lambda_id);
    let positions = zipped.positions(builder, ctx);
    let map = intrinsic_ref("lin_map", span, builder, ctx);
    Some(zipped.bind(call(map, vec![positions, callback], result_type.clone(), span), result_type))
}

fn call(func: TypedExpr, args: Vec<TypedExpr>, result_type: Type, span: lin_common::Span) -> TypedExpr {
    TypedExpr::Call { func: Box::new(func), args, result_type, is_tail: false, partial: false, span }
}

fn intrinsic_ref(name: &str, span: lin_common::Span, builder: &mut FuncBuilder, ctx: &mut LowerCtx) -> TypedExpr {
    let slot = ctx.fresh_slot();
    builder.intrinsic_slots.insert(slot, name.to_string());
    TypedExpr::LocalGet { slot, ty: Type::Null, span }
}

/// The two lists of a rewritten chain, each bound once before anything else runs.
struct Zipped {
    lists: [TypedExpr; 2],
    slots: [usize; 2],
    elems: [Type; 2],
    span: lin_common::Span,
}

impl Zipped {
    fn new(a: &TypedExpr, b: &TypedExpr, a_elem: Type, b_elem: Type, span: lin_common::Span, ctx: &mut LowerCtx) -> Self {
        Zipped { lists: [a.clone(), b.clone()], slots: [ctx.fresh_slot(), ctx.fresh_slot()], elems: [a_elem, b_elem], span }
    }

    fn list(&self, k: usize) -> TypedExpr {
        TypedExpr::LocalGet { slot: self.slots[k], ty: self.lists[k].ty(), span: self.span }
    }

    fn position(&self, ctx: &mut LowerCtx) -> TypedParam {
        TypedParam { slot: ctx.fresh_slot(), name: String::new(), ty: Type::Int32, default: None }
    }

    /// `range(0, n)` for the shorter of the two lengths.
    fn positions(&self, builder: &mut FuncBuilder, ctx: &mut LowerCtx) -> TypedExpr {
        let span = self.span;
        let length = intrinsic_ref("lin_length", span, builder, ctx);
        let len = |k: usize| call(length.clone(), vec![self.list(k)], Type::Int32, span);
        let shorter = TypedExpr::If {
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
        };
        let range = intrinsic_ref("lin_range", span, builder, ctx);
        call(range, vec![TypedExpr::IntLit(0, Type::Int32, span), shorter], Type::Array(Box::new(Type::Int32)), span)
    }

    /// A callback over pairs, at parameter `at`, as one over positions.
    fn take_positions(&self, callback: &TypedExpr, at: usize, ctx: &mut LowerCtx) -> Option<TypedExpr> {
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
        let position = self.position(ctx);
        let mut params = params.to_vec();
        params[at] = position.clone();
        Some(self.callback(params, &position, read, body, ret_type, captures, *lambda_id))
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
    ) -> TypedExpr {
        let span = self.span;
        let stmts = (0..2)
            .map(|k| TypedStmt::Val {
                slot: read[k],
                name: None,
                value: TypedExpr::Index {
                    object: Box::new(self.list(k)),
                    key: Box::new(TypedExpr::LocalGet { slot: position.slot, ty: Type::Int32, span }),
                    result_type: self.elems[k].clone(),
                    span,
                },
                ty: self.elems[k].clone(),
                annotated: false,
                span,
            })
            .collect();
        let mut captures = captures.to_vec();
        captures.extend((0..2).map(|k| Capture {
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

    fn bind(self, body: TypedExpr, ty: &Type) -> TypedExpr {
        let span = self.span;
        let stmts = self
            .lists
            .into_iter()
            .zip(self.slots)
            .map(|(value, slot)| TypedStmt::Val { slot, name: None, ty: value.ty(), value, annotated: false, span })
            .collect();
        TypedExpr::Block { stmts, expr: Box::new(body), ty: ty.clone(), span }
    }
}
