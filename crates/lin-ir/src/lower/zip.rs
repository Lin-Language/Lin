//! `zip(a, b)` consumed pair by pair by `map`, `reduce` or `for`: the two lists are walked directly and
//! no pair or pair list is built.
//!
//! Sound only when the pair is used as nothing but `pair[0]` and `pair[1]` and the callback cannot
//! write either list, since the elements are then read as the loop reaches them rather than all before
//! the first call.

use super::*;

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
    let split = PairSplit { pair: pair.slot, slots: [base, base + 1], tys: [*a_elem, *b_elem] };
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
            TypedExpr::IndexSet { .. } | TypedExpr::Function { .. } => return false,
            TypedExpr::Call { func, args, .. } => {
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
