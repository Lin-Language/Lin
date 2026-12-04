//! Per-parameter ownership convention for function-typed parameters (simplification stage 6,
//! decision 6): which callbacks a function merely CALLS during its own activation (`Borrow`), and
//! which it keeps, stores, returns or hands to a consumer (`Own`).
//!
//! The convention is inferred from the callee body, not from the type. A parameter is `Borrow`
//! only if every use is one of:
//!
//!   * the head of a call (`f(x)`), or
//!   * an argument to a call-scoped runtime intrinsic that invokes it before returning
//!     (`lin_for`, `lin_while`, `lin_some`, `lin_every`, `lin_find`, `lin_sort`, `lin_reduce`), or
//!   * captured by a closure that is itself a direct argument of such an intrinsic.
//!
//! Anything else (stored in a record/array, passed to another function, an intrinsic that may keep
//! it, captured by an escaping closure, rebound, returned) is `Own`. `lin_map`/`lin_filter` are
//! `Own` because one intrinsic serves both Array receivers (call-scoped) and `Stream` receivers (the
//! callback is captured by a lazy stream): until that dispatch is split the callback must be owned.
//!
//! Status: this is an ANALYSIS. The lowering still gives every function-typed parameter the
//! caller-retains / callee-releases convention (ADR-115 explains why flipping the ABI is a separate,
//! larger step), so nothing here changes emitted code; `LIN_DUMP_CALLBACK_CONV=1` prints the result
//! and the integration tests pin it for the callback-keeping stdlib sites.

use std::collections::HashMap;

use lin_check::typed_ir::{TypedExpr, TypedModule, TypedStmt};
use lin_check::types::Type;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CallbackConv {
    Borrow,
    Own,
}

/// The inferred convention of every function-typed parameter of one top-level function.
#[derive(Debug, Clone)]
pub struct FnCallbackConv {
    pub function: String,
    /// `(parameter name, convention)` for each parameter whose type is a function type.
    pub params: Vec<(String, CallbackConv)>,
}

/// Intrinsics that call their callback argument only during the call and never keep it.
const CALL_SCOPED_INTRINSICS: &[&str] =
    &["lin_for", "lin_while", "lin_some", "lin_every", "lin_find", "lin_sort", "lin_reduce", "lin_shared_with_lock"];

pub fn infer_callback_conventions(module: &TypedModule) -> Vec<FnCallbackConv> {
    // Top-level functions: (name, params, body).
    struct F<'a> {
        name: &'a str,
        params: Vec<(usize, &'a str, bool)>, // (slot, name, is function-typed)
        body: &'a TypedExpr,
    }
    let mut fns: Vec<F> = Vec::new();
    let mut by_slot: HashMap<usize, usize> = HashMap::new();
    for stmt in &module.statements {
        if let TypedStmt::Val { slot, name: Some(name), value: TypedExpr::Function { params, body, .. }, .. } = stmt {
            by_slot.insert(*slot, fns.len());
            fns.push(F {
                name,
                params: params.iter().map(|p| (p.slot, p.name.as_str(), matches!(p.ty, Type::Function { .. }))).collect(),
                body,
            });
        }
    }
    // Optimistic fixpoint: every function-typed parameter starts `Borrow`; a parameter becomes
    // `Own` when a use is not call-scoped, where passing it to a same-module function is call-scoped
    // exactly while that function's matching parameter is still `Borrow`. Ownership only grows, so
    // this terminates.
    let mut owned: Vec<Vec<bool>> = fns.iter().map(|f| vec![false; f.params.len()]).collect();
    loop {
        let mut changed = false;
        for fi in 0..fns.len() {
            for pi in 0..fns[fi].params.len() {
                if !fns[fi].params[pi].2 || owned[fi][pi] {
                    continue;
                }
                let mut is_owned = false;
                let borrowed_callee_arg = |callee_slot: usize, arg_idx: usize| -> bool {
                    by_slot
                        .get(&callee_slot)
                        .map(|&g| fns[g].params.get(arg_idx).map(|p| p.2).unwrap_or(false) && !owned[g][arg_idx])
                        .unwrap_or(false)
                };
                scan(fns[fi].body, fns[fi].params[pi].0, &module.intrinsics, &borrowed_callee_arg, false, &mut is_owned);
                if is_owned {
                    owned[fi][pi] = true;
                    changed = true;
                }
            }
        }
        if !changed {
            break;
        }
    }
    let mut out = Vec::new();
    for (fi, f) in fns.iter().enumerate() {
        let conv: Vec<(String, CallbackConv)> = f
            .params
            .iter()
            .enumerate()
            .filter(|(_, p)| p.2)
            .map(|(pi, p)| (p.1.to_string(), if owned[fi][pi] { CallbackConv::Own } else { CallbackConv::Borrow }))
            .collect();
        if !conv.is_empty() {
            out.push(FnCallbackConv { function: f.name.to_string(), params: conv });
        }
    }
    out
}

fn is_scoped_intrinsic(func: &TypedExpr, intrinsics: &HashMap<usize, String>) -> bool {
    matches!(func, TypedExpr::LocalGet { slot, .. }
        if intrinsics.get(slot).map(|n| CALL_SCOPED_INTRINSICS.contains(&n.as_str())).unwrap_or(false))
}

/// Walk `expr` looking for uses of `slot`; set `*owned` on any use that is not call-scoped.
/// `scoped_closure` is true while inside a closure that is a direct argument of a call-scoped
/// intrinsic (its captures cannot outlive the call).
fn scan(
    expr: &TypedExpr,
    slot: usize,
    intrinsics: &HashMap<usize, String>,
    borrowed_callee_arg: &dyn Fn(usize, usize) -> bool,
    scoped_closure: bool,
    owned: &mut bool,
) {
    if *owned {
        return;
    }
    match expr {
        TypedExpr::LocalGet { slot: s, .. } if *s == slot => {
            // A bare read that was not intercepted by the Call arms below: the value flows
            // somewhere (store, return, alias, argument of an ordinary call).
            *owned = true;
        }
        TypedExpr::Call { func, args, .. } => {
            // `f(x)`: the head is a borrowed use.
            let head_is_param = matches!(&**func, TypedExpr::LocalGet { slot: s, .. } if *s == slot);
            if !head_is_param {
                scan(func, slot, intrinsics, borrowed_callee_arg, scoped_closure, owned);
            }
            let scoped = is_scoped_intrinsic(func, intrinsics);
            let callee_slot = match &**func {
                TypedExpr::LocalGet { slot, .. } => Some(*slot),
                _ => None,
            };
            for (ai, a) in args.iter().enumerate() {
                // An argument position that does not keep its value: a call-scoped intrinsic, or a
                // same-module function whose matching parameter is itself `Borrow`.
                let borrowed_pos = scoped || callee_slot.map(|c| borrowed_callee_arg(c, ai)).unwrap_or(false);
                match a {
                    TypedExpr::LocalGet { slot: s, .. } if *s == slot && borrowed_pos => {}
                    // A closure literal passed to a borrowing position cannot outlive the call.
                    TypedExpr::Function { body, .. } if borrowed_pos => {
                        scan(body, slot, intrinsics, borrowed_callee_arg, true, owned)
                    }
                    other => scan(other, slot, intrinsics, borrowed_callee_arg, scoped_closure, owned),
                }
            }
        }
        TypedExpr::Function { body, captures, .. } => {
            if captures.iter().any(|c| c.outer_slot == slot) && !scoped_closure {
                // Captured by a closure that may outlive this activation.
                *owned = true;
            } else {
                scan(body, slot, intrinsics, borrowed_callee_arg, scoped_closure, owned);
            }
        }
        other => for_each_child(other, &mut |c| scan(c, slot, intrinsics, borrowed_callee_arg, scoped_closure, owned)),
    }
}

fn for_each_child(expr: &TypedExpr, f: &mut dyn FnMut(&TypedExpr)) {
    crate::monomorphize::for_each_child_pub(expr, f)
}
