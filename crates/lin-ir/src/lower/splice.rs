//! Local helpers that are only ever called are not built: each call is the helper's body, so what it
//! captures stays the enclosing function's own variables (PERFORMANCE.md § Spliced helpers).

use std::collections::{HashMap, HashSet};
use std::rc::Rc;

use lin_check::typed_ir::{for_each_child_mut, for_each_child_stmt_mut, TypedExpr, TypedParam, TypedStmt};
use lin_check::types::Type;

use super::call::not_tail;
use super::combinator::{combinator_callee_name, inlinable_capturing_lambda};
use super::*;

/// A body called from more than one place is copied only up to this size, in expression nodes.
const MAX_COPIED_NODES: usize = 40;
/// And only while its copies add up to no more than this.
const MAX_TOTAL_NODES: usize = 240;

/// A helper left unbuilt.
pub(crate) struct Spliced {
    function: TypedExpr,
    /// What each capture was bound to where the helper was declared.
    captures: Vec<(usize, Temp)>,
}

struct Candidate {
    index: usize,
    arity: usize,
    params: Vec<Type>,
    ret: Type,
    /// The candidate, if any, whose body holds each call.
    sites: Vec<Option<usize>>,
    used_otherwise: bool,
    size: usize,
}

struct Scan<'a> {
    candidates: HashMap<usize, Candidate>,
    builder: &'a FuncBuilder,
    ctx: &'a LowerCtx,
    index: usize,
    owner: Option<usize>,
    /// Inside a function value that is built, where a helper can only be used as a value.
    closed: bool,
}

impl Scan<'_> {
    fn inlines_its_callbacks(&self, call: &TypedExpr) -> bool {
        if matches!(
            combinator_callee_name(call, self.builder, self.ctx),
            Some("for" | "while" | "map" | "filter" | "reduce" | "some" | "every" | "find")
        ) {
            return true;
        }
        // The searches, and the condition-only `while` overload.
        let TypedExpr::Call { func, args, .. } = call else { return false };
        let TypedExpr::LocalGet { slot, .. } = func.as_ref() else { return false };
        if self.builder.intrinsic_slots.get(slot).is_some_and(|i| matches!(i.as_str(), "lin_some" | "lin_every" | "lin_find")) {
            return true;
        }
        self.ctx.import_fn_slots.get(slot).is_some_and(|(sym, _)| {
            matches!(sym.split('$').next(), Some("std_iter_some" | "std_iter_every" | "std_iter_find"))
                || (args.len() == 1 && sym.starts_with("std_iter_while"))
        })
    }

    fn walk(&mut self, e: &mut TypedExpr) {
        let combinator = self.inlines_its_callbacks(e);
        match e {
            TypedExpr::LocalGet { slot, .. } => {
                if let Some(c) = self.candidates.get_mut(slot) {
                    c.used_otherwise = true;
                }
            }
            TypedExpr::Call { func, args, partial, result_type, .. } => {
                if let TypedExpr::LocalGet { slot, .. } = func.as_ref() {
                    if let Some(c) = self.candidates.get_mut(slot) {
                        let fits = args.len() == c.arity
                            && args.iter().zip(&c.params).all(|(a, p)| {
                                let a = a.ty();
                                a == *p || (a.is_numeric() && p.is_numeric())
                            });
                        if !self.closed && !*partial && fits && *result_type == c.ret && self.index > c.index {
                            c.sites.push(self.owner);
                        } else {
                            c.used_otherwise = true;
                        }
                        args.iter_mut().for_each(|a| self.walk(a));
                        return;
                    }
                }
                if combinator && !args.first().is_some_and(|a| matches!(a.ty(), Type::Stream(_))) {
                    self.walk(func);
                    for a in args {
                        match a {
                            TypedExpr::Function { body, .. } => self.walk(body),
                            other => self.walk(other),
                        }
                    }
                } else {
                    for_each_child_mut(e, &mut |c| self.walk(c));
                }
            }
            TypedExpr::Function { .. } => {
                let closed = std::mem::replace(&mut self.closed, true);
                for_each_child_mut(e, &mut |c| self.walk(c));
                self.closed = closed;
            }
            _ => for_each_child_mut(e, &mut |c| self.walk(c)),
        }
    }
}

/// Whether a function declared to return `ret` yields nothing: its body's value is dropped.
fn void(ret: &Type) -> bool {
    matches!(ret, Type::Null)
}

/// Whether `body` can stand where a call of a function declared to return `ret` stood: unless that is
/// nothing, it yields that type itself where it does not `return`, which converts as it does anywhere.
fn body_fits(body: &TypedExpr, ret: &Type) -> bool {
    let ty = body.ty();
    void(ret) || ty == *ret || matches!(ty, Type::Never)
}

fn size(e: &mut TypedExpr) -> usize {
    let mut nodes = 1;
    for_each_child_mut(e, &mut |c| nodes += size(c));
    nodes
}

/// The helpers of the block `stmts; tail` to splice.
pub(crate) fn choose(stmts: &[TypedStmt], tail: Option<&TypedExpr>, builder: &FuncBuilder, ctx: &LowerCtx) -> HashSet<usize> {
    if !ctx.splice_helpers {
        return HashSet::new();
    }
    let mut candidates = HashMap::new();
    let mut order = Vec::new();
    for (index, stmt) in stmts.iter().enumerate() {
        let TypedStmt::Val { slot, value: TypedExpr::Function { name, params, body, ret_type, .. }, .. } = stmt else { continue };
        // A part of a long literal is a function so that it is compiled by itself.
        if name.as_ref().is_some_and(|n| n.starts_with(crate::split_literals::PART_PREFIX))
            || ctx.global_fn_slots.contains_key(slot)
            || ctx.global_val_slots.contains_key(slot)
            || params.iter().any(|p: &TypedParam| p.default.is_some() || ctx.slot_is_cell(p.slot))
        {
            continue;
        }
        if !body_fits(body, ret_type) {
            continue;
        }
        let mut body = body.as_ref().clone();
        order.push(*slot);
        candidates.insert(
            *slot,
            Candidate {
                index,
                arity: params.len(),
                params: params.iter().map(|p| p.ty.clone()).collect(),
                ret: ret_type.clone(),
                sites: Vec::new(),
                used_otherwise: false,
                size: size(&mut body),
            },
        );
    }
    if candidates.is_empty() {
        return HashSet::new();
    }
    let mut scan = Scan { candidates, builder, ctx, index: 0, owner: None, closed: false };
    for (index, stmt) in stmts.iter().enumerate() {
        scan.index = index;
        let mut stmt = stmt.clone();
        match &mut stmt {
            TypedStmt::Val { slot, value: TypedExpr::Function { body, .. }, .. } if scan.candidates.contains_key(slot) => {
                scan.owner = Some(*slot);
                scan.walk(body);
                scan.owner = None;
            }
            other => for_each_child_stmt_mut(other, &mut |e| scan.walk(e)),
        }
    }
    if let Some(tail) = tail {
        scan.index = stmts.len();
        scan.walk(&mut tail.clone());
    }
    let mut candidates = scan.candidates;
    // A helper only calls helpers declared before it: sizes include what they bring with them.
    for &slot in &order {
        let brought: usize = order
            .iter()
            .filter(|g| **g != slot)
            .map(|g| candidates[g].size * candidates[g].sites.iter().filter(|o| **o == Some(slot)).count())
            .sum();
        candidates.get_mut(&slot).expect("candidate").size += brought;
    }
    let mut chosen = HashSet::new();
    for &slot in order.iter().rev() {
        let c = &candidates[&slot];
        let copies = c.sites.len();
        if !c.used_otherwise
            && copies > 0
            && c.sites.iter().all(|o| o.map_or(true, |o| chosen.contains(&o)))
            && (copies == 1 || (c.size <= MAX_COPIED_NODES && c.size * copies <= MAX_TOTAL_NODES))
        {
            chosen.insert(slot);
        }
    }
    chosen
}

/// Leave the helper `function`, chosen for `slot`, unbuilt, if its captures can be read where it is called.
pub(crate) fn declare(slot: usize, function: &TypedExpr, builder: &mut FuncBuilder, ctx: &LowerCtx) -> bool {
    if !builder.splice_candidates.contains(&slot) || inlinable_capturing_lambda(function, builder, ctx).is_none() {
        return false;
    }
    let TypedExpr::Function { captures, .. } = function else { return false };
    let captures = captures.iter().filter_map(|c| builder.slots.get(&c.outer_slot).map(|t| (c.outer_slot, *t))).collect();
    builder.spliced.insert(slot, Rc::new(Spliced { function: function.clone(), captures }));
    true
}

/// The helper in `slot` as a value, for a function value built after all over an environment naming it.
pub(crate) fn materialize(slot: usize, builder: &mut FuncBuilder, ctx: &mut LowerCtx) -> Option<Temp> {
    let spliced = builder.spliced.get(&slot)?.clone();
    let outer = builder.slots.clone();
    builder.slots.extend(spliced.captures.iter().copied());
    let value = lower_expr(&spliced.function, builder, ctx);
    builder.slots = outer;
    Some(value)
}

/// A call of a spliced helper: its parameters bound as `val`s to the arguments, then its body.
pub(crate) fn call(slot: usize, args: &[TypedExpr], result_type: &Type, builder: &mut FuncBuilder, ctx: &mut LowerCtx) -> Option<Temp> {
    let spliced = builder.spliced.get(&slot)?.clone();
    let TypedExpr::Function { params, body, ret_type, span, .. } = &spliced.function else { return None };
    let bindings: Vec<TypedStmt> = params
        .iter()
        .zip(args)
        .map(|(p, a)| TypedStmt::Val {
            slot: p.slot,
            name: Some(p.name.clone()),
            value: a.clone(),
            ty: p.ty.clone(),
            annotated: true,
            span: *span,
        })
        .collect();
    let mut body = body.as_ref().clone();
    not_tail(&mut body);
    let outer = builder.slots.clone();
    let views = lower_block_stmts(&bindings, Some(&body), builder, ctx);
    builder.slots.extend(spliced.captures.iter().copied());
    begin_ret_exit(builder, ret_type.clone());
    let mut raw = lower_expr(&body, builder, ctx);
    let mut raw_ty = builder.temp_types.get(&raw).cloned().unwrap_or_else(|| body.ty());
    if void(ret_type) && !builder.is_current_block_terminated() {
        (raw, raw_ty) = (builder.const_temp(Const::Null), Type::Null);
    }
    let (value, ty) = finish_ret_exit(builder, raw, raw_ty);
    let value = coerce_arg_to_param_repr(value, &ty, result_type, builder);
    for view in views {
        ctx.packed_elem_slots.remove(&view);
    }
    builder.slots = outer;
    Some(value)
}
