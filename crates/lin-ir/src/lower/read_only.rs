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
                if kept { Err(()) } else { Ok(shared && reaches(&e.ty())) }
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
/// module calls.
pub(crate) fn read_only_params(
    functions: &[((usize, usize), &TypedExpr)],
    target: &dyn Fn(usize, usize) -> Vec<(usize, usize)>,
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
    let mut read_only: HashSet<Param> = passed.keys().copied().collect();
    loop {
        let dropped: Vec<Param> = read_only.iter().filter(|p| passed[p].iter().any(|q| !read_only.contains(q))).copied().collect();
        if dropped.is_empty() {
            return read_only;
        }
        for p in dropped {
            read_only.remove(&p);
        }
    }
}
