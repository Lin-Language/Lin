//! Which parameters a function only reads: nothing reached through them is stored, returned,
//! captured or written. Everything not understood is taken to keep it.

use std::collections::{HashMap, HashSet};

use lin_check::typed_ir::*;
use lin_check::types::Type;

use crate::container_safety::for_each_child;

/// A parameter: module, the slot of its function, and its position.
pub(crate) type Param = (usize, usize, usize);

/// Whether a value of type `ty` can be a way to reach a container.
fn reaches(ty: &Type) -> bool {
    if let Type::Union(members) = ty {
        return members.iter().any(reaches);
    }
    !(ty.is_flat_scalar() || ty.is_string_ish() || matches!(ty, Type::Bool | Type::Null | Type::IntLit(_) | Type::Never))
}

struct Walk<'a> {
    /// The bindings that reach the parameter.
    aliases: HashSet<usize>,
    /// The parameters it is passed on to, which have to be read-only as well.
    passed: Vec<Param>,
    target: &'a dyn Fn(usize) -> Vec<(usize, usize)>,
}

impl Walk<'_> {
    /// Whether `e` evaluates to something that reaches the parameter, or `Err` where it is kept.
    fn visit(&mut self, e: &TypedExpr) -> Result<bool, ()> {
        match e {
            TypedExpr::LocalGet { slot, ty, .. } => Ok(self.aliases.contains(slot) && reaches(ty)),
            TypedExpr::Block { stmts, expr, .. } => {
                for stmt in stmts.iter() {
                    match stmt {
                        TypedStmt::Val { slot, value, .. } => {
                            if self.visit(value)? {
                                self.aliases.insert(*slot);
                            }
                        }
                        TypedStmt::Expr(value) => {
                            self.visit(value)?;
                        }
                        TypedStmt::Var { value, .. } => self.consume(value)?,
                        TypedStmt::Destructure { value, .. } | TypedStmt::ArrayDestructure { value, .. } => self.consume(value)?,
                        TypedStmt::Import { .. } | TypedStmt::ForeignImport { .. } => {}
                        _ => return Err(()),
                    }
                }
                self.visit(expr)
            }
            TypedExpr::If { cond, then_br, else_br, .. } => {
                self.visit(cond)?;
                Ok(self.visit(then_br)? | self.visit(else_br)?)
            }
            TypedExpr::Match { scrutinee, arms, .. } => {
                let shared = self.visit(scrutinee)?;
                let mut result = false;
                for arm in arms {
                    if shared {
                        if let TypedMatchPattern::Is(p) | TypedMatchPattern::Has(p) = &arm.pattern {
                            bindings(p, &mut self.aliases);
                        }
                    }
                    if let Some(guard) = &arm.guard {
                        self.visit(guard)?;
                    }
                    result |= self.visit(&arm.body)?;
                }
                Ok(result)
            }
            TypedExpr::Call { func, args, .. } => {
                self.consume(func)?;
                let targets = match func.as_ref() {
                    TypedExpr::LocalGet { slot, .. } => (self.target)(*slot),
                    _ => Vec::new(),
                };
                for (i, arg) in args.iter().enumerate() {
                    if self.visit(arg)? {
                        if targets.is_empty() {
                            return Err(());
                        }
                        self.passed.extend(targets.iter().map(|(m, s)| (*m, *s, i)));
                    }
                }
                Ok(false)
            }
            TypedExpr::Function { body, .. } => {
                if self.visit(body)? || self.uses(body) {
                    Err(())
                } else {
                    Ok(false)
                }
            }
            TypedExpr::FieldGet { .. }
            | TypedExpr::Index { .. }
            | TypedExpr::Coerce { .. }
            | TypedExpr::BinaryOp { .. } => {
                let mut shared = false;
                let mut kept = false;
                for_each_child(e, &mut |child| match self.visit(child) {
                    Ok(s) => shared |= s,
                    Err(()) => kept = true,
                });
                if kept { Err(()) } else { Ok(shared && reaches(&e.ty_ref())) }
            }
            TypedExpr::Is { .. } | TypedExpr::UnaryOp { .. } | TypedExpr::StringInterp { .. } => {
                let mut kept = false;
                for_each_child(e, &mut |child| kept |= self.visit(child).is_err());
                if kept { Err(()) } else { Ok(false) }
            }
            _ => {
                let mut kept = false;
                for_each_child(e, &mut |child| kept |= self.visit(child) != Ok(false));
                if kept { Err(()) } else { Ok(false) }
            }
        }
    }

    fn consume(&mut self, e: &TypedExpr) -> Result<(), ()> {
        match self.visit(e)? {
            true => Err(()),
            false => Ok(()),
        }
    }

    fn uses(&self, e: &TypedExpr) -> bool {
        let mut found = matches!(e, TypedExpr::LocalGet { slot, .. } if self.aliases.contains(slot));
        for_each_child(e, &mut |child| found |= self.uses(child));
        found
    }
}

fn bindings(pattern: &TypedPattern, into: &mut HashSet<usize>) {
    match pattern {
        TypedPattern::Binding(slot, ..) => {
            into.insert(*slot);
        }
        TypedPattern::Object { fields, rest, .. } => {
            into.extend(rest);
            into.extend(fields.iter().filter_map(|f| f.binding_slot));
        }
        TypedPattern::Array { elements, rest, .. } => {
            into.extend(rest);
            elements.iter().for_each(|p| bindings(p, into));
        }
        _ => {}
    }
}

/// The parameters of `functions` that are only read. `target` names the functions a slot of a
/// module calls, and `settled` holds the answers for those of them not in `functions`.
pub(crate) fn read_only_params(
    functions: &[((usize, usize), &TypedExpr)],
    target: &dyn Fn(usize, usize) -> Vec<(usize, usize)>,
    settled: &HashSet<Param>,
) -> HashSet<Param> {
    let mut passed: HashMap<Param, Vec<Param>> = HashMap::new();
    for ((module, slot), function) in functions {
        let TypedExpr::Function { params, body, .. } = function else { continue };
        for (i, p) in params.iter().enumerate() {
            if !reaches(&p.ty) {
                continue;
            }
            let calls = |s: usize| target(*module, s);
            let mut walk = Walk { aliases: HashSet::from([p.slot]), passed: Vec::new(), target: &calls };
            if walk.visit(body) == Ok(false) {
                passed.insert((*module, *slot, i), walk.passed);
            }
        }
    }
    closed(passed, settled)
}

/// What a call of a slot does with a list given to it.
pub(crate) enum Takes {
    /// A stdlib function that reads its first argument and keeps no hold of it.
    Reader {
        /// It calls the functions it is given before it returns, and keeps none of them.
        runs_callbacks: bool,
    },
    /// `while`: it calls the function it is given until it answers false, and keeps none of it.
    Loop,
    /// One of these user functions.
    Functions(Vec<(usize, usize)>),
    Unknown,
}

/// The parameters whose list is only indexed, read by the stdlib or passed on to such a parameter,
/// in the body or in a callback the stdlib runs while it lasts, so the function keeps no hold of the
/// list itself. Its elements may go anywhere.
pub(crate) fn list_only_params(
    functions: &[((usize, usize), &TypedExpr)],
    takes: &dyn Fn(usize, usize) -> Takes,
    settled: &HashSet<Param>,
) -> HashSet<Param> {
    let mut passed: HashMap<Param, Vec<Param>> = HashMap::new();
    for ((module, slot), function) in functions {
        let TypedExpr::Function { params, body, .. } = function else { continue };
        for (i, p) in params.iter().enumerate() {
            let mut on = Vec::new();
            if matches!(p.ty, Type::Array(_)) && list_only(p.slot, body, &|s| takes(*module, s), &mut on) {
                passed.insert((*module, *slot, i), on);
            }
        }
    }
    closed(passed, settled)
}

/// The parameters of `passed` all of whose onward parameters are among them or `settled` too.
fn closed(passed: HashMap<Param, Vec<Param>>, settled: &HashSet<Param>) -> HashSet<Param> {
    let mut kept: HashSet<Param> = passed.keys().copied().collect();
    loop {
        let dropped: Vec<Param> = kept.iter().filter(|p| passed[p].iter().any(|q| !kept.contains(q) && !settled.contains(q))).copied().collect();
        if dropped.is_empty() {
            return kept;
        }
        for p in dropped {
            kept.remove(&p);
        }
    }
}

fn list_only(slot: usize, e: &TypedExpr, takes: &dyn Fn(usize) -> Takes, passed: &mut Vec<Param>) -> bool {
    let is_list = |e: &TypedExpr| {
        matches!(crate::lower::joined_ranges::peel_widening(e), TypedExpr::LocalGet { slot: s, .. } if *s == slot)
    };
    match e {
        TypedExpr::LocalGet { slot: s, .. } => *s != slot,
        TypedExpr::LocalSet { slot: s, value, .. } => *s != slot && list_only(slot, value, takes, passed),
        TypedExpr::Index { object, key, .. } if is_list(object) => list_only(slot, key, takes, passed),
        TypedExpr::Function { captures, .. } => captures.iter().all(|c| c.outer_slot != slot),
        TypedExpr::Call { func, args, partial: false, .. } => {
            let takes_it = match func.as_ref() {
                TypedExpr::LocalGet { slot: callee, .. } => takes(*callee),
                _ => Takes::Unknown,
            };
            // Over a stream the callback is kept for later.
            let runs = match takes_it {
                Takes::Loop => true,
                Takes::Reader { runs_callbacks } => {
                    runs_callbacks
                        && args.first().is_some_and(|list| {
                            matches!(*crate::lower::joined_ranges::peel_widening(list).ty_ref(), Type::Array(_) | Type::FixedArray(_) | Type::Iterator(_))
                        })
                }
                _ => false,
            };
            list_only(slot, func, takes, passed)
                && args.iter().enumerate().all(|(i, arg)| {
                    if !is_list(arg) {
                        return match crate::lower::joined_ranges::peel_widening(arg) {
                            TypedExpr::Function { params, body, .. } if runs => {
                                params.iter().all(|p| p.default.is_none()) && list_only(slot, body, takes, passed)
                            }
                            _ => list_only(slot, arg, takes, passed),
                        };
                    }
                    match &takes_it {
                        Takes::Reader { .. } => i == 0,
                        Takes::Loop => false,
                        Takes::Functions(targets) => {
                            passed.extend(targets.iter().map(|(m, s)| (*m, *s, i)));
                            true
                        }
                        Takes::Unknown => false,
                    }
                })
        }
        _ => {
            let mut ok = true;
            for_each_child(e, &mut |child| ok = ok && list_only(slot, child, takes, passed));
            ok
        }
    }
}
