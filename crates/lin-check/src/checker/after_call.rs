//! Narrowed `var`s read after a call that may have assigned them.
//!
//! Where the function that assigns is declared further on, or reaches here as a value, checking the
//! call does not widen the variable. The narrowing is kept, since refusing it would refuse correct
//! programs, and the first read after such a call on each path tests the value and faults if it no
//! longer fits, unless a test the program has made since shows that it does. A function literal
//! needs no test of what it sees narrowed from outside: it is not narrowed there when anything can
//! assign the variable.

use super::Checker;
use crate::compat::is_compatible;
use crate::typed_ir::{for_each_child_mut, TypedExpr, TypedMatchPattern, TypedModule, TypedPattern, TypedStmt};
use crate::types::Type;
use lin_parse::ast::BinOp;
use std::collections::{HashMap, HashSet};

/// The variables a call may have assigned since they were last tested, each with the type a test of
/// the program's own has shown it to have since, if one has.
type Dirty = HashMap<usize, Option<Type>>;

fn join(dirty: &mut Dirty, other: Dirty) {
    for (slot, proof) in other {
        let known = dirty.entry(slot).or_insert_with(|| proof.clone());
        if *known != proof {
            *known = None;
        }
    }
}

/// The `var`s that some function literal assigns.
struct Vars<'a> {
    checker: &'a Checker,
    declared: HashMap<usize, (String, Type)>,
    /// What calling each `val` function may assign, of those variables.
    functions: HashMap<usize, HashSet<usize>>,
}

impl Checker {
    pub(crate) fn test_narrowed_reads_after_calls(&self, module: &mut TypedModule) {
        let mut assigned = HashSet::new();
        for stmt in &mut module.statements {
            each_expr(stmt, &mut |e| assigned_in_functions(e, false, &mut assigned));
        }
        if assigned.is_empty() {
            return;
        }
        let mut declared = HashMap::new();
        let mut literals = Vec::new();
        for stmt in &mut module.statements {
            declare(stmt, &mut declared, &mut literals);
            each_expr(stmt, &mut |e| survey(e, &mut declared, &mut literals));
        }
        declared.retain(|slot, _| assigned.contains(slot));
        if declared.is_empty() {
            return;
        }
        let mut vars = Vars { checker: self, declared, functions: literals.iter().map(|(slot, _)| (*slot, HashSet::new())).collect() };
        loop {
            let mut grew = false;
            for (slot, body) in &literals {
                let effects = vars.assigns(body);
                let known = vars.functions.entry(*slot).or_default();
                let before = known.len();
                known.extend(effects);
                grew |= known.len() != before;
            }
            if !grew {
                break;
            }
        }
        let mut dirty = Dirty::new();
        for stmt in &mut module.statements {
            each_expr(stmt, &mut |e| vars.follow(e, &mut dirty));
        }
    }
}

fn each_expr(stmt: &mut TypedStmt, f: &mut dyn FnMut(&mut TypedExpr)) {
    match stmt {
        TypedStmt::Val { value, .. }
        | TypedStmt::Var { value, .. }
        | TypedStmt::Destructure { value, .. }
        | TypedStmt::ArrayDestructure { value, .. } => f(value),
        TypedStmt::Expr(e) => f(e),
        _ => {}
    }
}

/// Note a `var`'s declared type, and the body of a `val` function.
fn declare(stmt: &TypedStmt, declared: &mut HashMap<usize, (String, Type)>, literals: &mut Vec<(usize, TypedExpr)>) {
    match stmt {
        TypedStmt::Var { slot, name: Some(name), ty, .. } => {
            declared.insert(*slot, (name.clone(), ty.clone()));
        }
        TypedStmt::Val { slot, value: TypedExpr::Function { body, .. }, .. } => literals.push((*slot, (**body).clone())),
        _ => {}
    }
}

fn assigned_in_functions(expr: &mut TypedExpr, in_function: bool, assigned: &mut HashSet<usize>) {
    if let TypedExpr::LocalSet { slot, .. } = expr {
        if in_function {
            assigned.insert(*slot);
        }
    }
    let in_function = in_function || matches!(expr, TypedExpr::Function { .. });
    for_each_child_mut(expr, &mut |c| assigned_in_functions(c, in_function, assigned));
}

/// `declare` every statement of the blocks in `expr`.
fn survey(expr: &mut TypedExpr, declared: &mut HashMap<usize, (String, Type)>, literals: &mut Vec<(usize, TypedExpr)>) {
    if let TypedExpr::Block { stmts, .. } = expr {
        stmts.iter().for_each(|s| declare(s, declared, literals));
    }
    for_each_child_mut(expr, &mut |c| survey(c, declared, literals));
}

/// Whether `expr` is a test that faults, as the read it guards makes one.
fn faults(expr: &TypedExpr) -> bool {
    match expr {
        TypedExpr::Fault { .. } => true,
        TypedExpr::If { then_br, else_br, .. } => faults(then_br) || faults(else_br),
        _ => false,
    }
}

impl Vars<'_> {
    fn all(&self) -> HashSet<usize> {
        self.declared.keys().copied().collect()
    }

    /// What running `expr` may assign. A function literal in it runs only if something calls it.
    fn assigns(&self, expr: &TypedExpr) -> HashSet<usize> {
        let mut out = HashSet::new();
        match expr {
            TypedExpr::Function { .. } => return out,
            TypedExpr::LocalSet { slot, .. } if self.declared.contains_key(slot) => {
                out.insert(*slot);
            }
            TypedExpr::Call { .. } => out = self.called(expr),
            _ => {}
        }
        crate::typed_ir::for_each_child(expr, &mut |c| out.extend(self.assigns(c)));
        out
    }

    /// What the call itself may assign, once its operands are evaluated.
    fn called(&self, call: &TypedExpr) -> HashSet<usize> {
        let TypedExpr::Call { func, args, partial: false, .. } = call else { return HashSet::new() };
        if self.checker.call_writes_nothing(call) {
            return HashSet::new();
        }
        match func.as_ref() {
            TypedExpr::Function { body, .. } => self.assigns(body),
            TypedExpr::LocalGet { slot, .. } => {
                if let Some(known) = self.functions.get(slot) {
                    return known.clone();
                }
                if !self.checker.is_library(*slot) {
                    return self.all();
                }
                // A library function runs user code only through what it is handed.
                let mut out = HashSet::new();
                for arg in args {
                    out.extend(self.run_by(arg));
                }
                out
            }
            _ => self.all(),
        }
    }

    /// What a callee handed `arg` may assign by running it.
    fn run_by(&self, arg: &TypedExpr) -> HashSet<usize> {
        match arg {
            TypedExpr::Coerce { expr, .. } => self.run_by(expr),
            TypedExpr::Function { body, .. } => self.assigns(body),
            TypedExpr::LocalGet { slot, .. } if self.functions.contains_key(slot) => self.functions[slot].clone(),
            _ => {
                let ty = arg.ty();
                if self.checker.mentions_function(&ty, 4) || self.checker.mentions_stream(&ty) || matches!(ty, Type::Opaque(..)) {
                    self.all()
                } else {
                    HashSet::new()
                }
            }
        }
    }

    /// Whether `expr` reads a variable at another type than it is declared with.
    fn narrowed_read(&self, expr: &TypedExpr) -> Option<usize> {
        let TypedExpr::LocalGet { slot, ty, .. } = expr else { return None };
        let (_, declared) = self.declared.get(slot)?;
        (ty != declared).then_some(*slot)
    }

    /// A test reads whatever the variable now holds, so it needs no test of its own.
    fn read_as_declared(&self, operand: &mut TypedExpr, dirty: &Dirty) {
        if let Some(slot) = self.narrowed_read(operand).filter(|slot| dirty.contains_key(slot)) {
            if let TypedExpr::LocalGet { ty, .. } = operand {
                *ty = self.declared[&slot].1.clone();
            }
        }
    }

    /// Note what passing the test `pattern` of `tested` shows.
    fn prove(&self, tested: &TypedExpr, pattern: &TypedPattern, dirty: &mut Dirty) {
        let TypedExpr::LocalGet { slot, .. } = tested else { return };
        if let (Some(proof), TypedPattern::TypeCheck(ty, _) | TypedPattern::TypeCheckDeep(ty, ..)) = (dirty.get_mut(slot), pattern) {
            *proof = Some(ty.clone());
        }
    }

    /// Note what `cond` shows when it comes out as `outcome`.
    fn prove_by(&self, cond: &TypedExpr, outcome: bool, dirty: &mut Dirty) {
        match cond {
            TypedExpr::Is { expr, pattern, .. } if outcome => self.prove(expr, pattern, dirty),
            TypedExpr::BinaryOp { left, op: op @ (BinOp::And | BinOp::Or), right, .. } if outcome == (*op == BinOp::And) => {
                self.prove_by(left, outcome, dirty);
                self.prove_by(right, outcome, dirty);
            }
            // Unequal to a value that is a type of its own, so of one of the other members.
            TypedExpr::BinaryOp { left, op: op @ (BinOp::Eq | BinOp::NotEq), right, .. } if outcome == (*op == BinOp::NotEq) => {
                for (tested, value) in [(left, right), (right, left)] {
                    let (TypedExpr::LocalGet { slot, .. }, true) = (tested.as_ref(), is_literal(value)) else { continue };
                    let (Some(proof), Some((_, declared))) = (dirty.get_mut(slot), self.declared.get(slot)) else { continue };
                    let excluded = match value.as_ref() {
                        TypedExpr::NullLit(..) => Type::Null,
                        TypedExpr::StringLit(v, ..) => Type::StrLit(v.clone()),
                        TypedExpr::IntLit(v, ..) => Type::IntLit(*v),
                        _ => continue,
                    };
                    let Type::Union(members) = self.checker.resolved(declared) else { continue };
                    let rest = members.into_iter().filter(|m| *m != excluded).collect();
                    *proof = Some(Type::flatten_union(rest));
                }
            }
            _ => {}
        }
    }

    /// Walk `expr` in the order it runs.
    fn follow(&self, expr: &mut TypedExpr, dirty: &mut Dirty) {
        if let Some(slot) = self.narrowed_read(expr) {
            if let Some(proof) = dirty.get(&slot) {
                let TypedExpr::LocalGet { ty, span, .. } = expr else { unreachable!() };
                if proof.as_ref().is_some_and(|p| is_compatible(&self.checker.resolved(p), &self.checker.resolved(ty))) {
                    return;
                }
                dirty.remove(&slot);
                let (narrowed, span) = (ty.clone(), *span);
                let (name, declared) = &self.declared[&slot];
                let held = TypedExpr::LocalGet { slot, ty: declared.clone(), span };
                let read = std::mem::replace(expr, TypedExpr::NullLit(span));
                *expr = self.checker.checked_read(&held, &narrowed, name, "by a call", read, span);
            }
            return;
        }
        match expr {
            TypedExpr::Function { params, body, .. } => {
                let mut inner = Dirty::new();
                for default in params.iter_mut().filter_map(|p| p.default.as_mut()) {
                    self.follow(default, &mut inner);
                }
                self.follow(body, &mut inner);
            }
            TypedExpr::LocalSet { slot, value, .. } => {
                self.follow(value, dirty);
                dirty.remove(slot);
            }
            TypedExpr::Call { .. } => {
                for_each_child_mut(expr, &mut |c| self.follow(c, dirty));
                dirty.extend(self.called(expr).into_iter().map(|slot| (slot, None)));
            }
            TypedExpr::Block { stmts, expr: tail, .. } => {
                // The read of a condition's unsure narrowing has tested the value already.
                if let ([TypedStmt::Expr(test)], TypedExpr::LocalGet { slot, .. }) = (stmts.as_slice(), tail.as_ref()) {
                    if faults(test) {
                        dirty.remove(slot);
                        return;
                    }
                }
                for stmt in stmts {
                    each_expr(stmt, &mut |e| self.follow(e, dirty));
                }
                self.follow(tail, dirty);
            }
            TypedExpr::If { cond, then_br, else_br, .. } => {
                self.follow(cond, dirty);
                let mut other = dirty.clone();
                self.prove_by(cond, true, dirty);
                self.prove_by(cond, false, &mut other);
                self.follow(then_br, dirty);
                self.follow(else_br, &mut other);
                join(dirty, other);
            }
            TypedExpr::Match { scrutinee, arms, .. } => {
                self.follow(scrutinee, dirty);
                let mut entry = dirty.clone();
                let mut after = Dirty::new();
                for arm in arms {
                    let mut body = entry.clone();
                    if let TypedMatchPattern::Is(pattern) = &arm.pattern {
                        self.prove(scrutinee, pattern, &mut body);
                    }
                    if let Some(guard) = &mut arm.guard {
                        self.follow(guard, &mut body);
                        // A guard that fails has still run.
                        join(&mut entry, body.clone());
                        self.prove_by(guard, true, &mut body);
                    }
                    self.follow(&mut arm.body, &mut body);
                    join(&mut after, body);
                }
                *dirty = after;
            }
            TypedExpr::BinaryOp { left, op: op @ (BinOp::And | BinOp::Or), right, .. } => {
                self.follow(left, dirty);
                let mut other = dirty.clone();
                self.prove_by(left, *op == BinOp::And, &mut other);
                self.follow(right, &mut other);
                join(dirty, other);
            }
            TypedExpr::BinaryOp { left, op: BinOp::Eq | BinOp::NotEq, right, .. } => {
                if is_literal(right) {
                    self.read_as_declared(left, dirty);
                }
                if is_literal(left) {
                    self.read_as_declared(right, dirty);
                }
                for_each_child_mut(expr, &mut |c| self.follow(c, dirty));
            }
            TypedExpr::Is { expr: tested, .. } => {
                self.read_as_declared(tested, dirty);
                self.follow(tested, dirty);
            }
            _ => for_each_child_mut(expr, &mut |c| self.follow(c, dirty)),
        }
    }
}

fn is_literal(expr: &TypedExpr) -> bool {
    matches!(
        expr,
        TypedExpr::NullLit(..) | TypedExpr::BoolLit(..) | TypedExpr::IntLit(..) | TypedExpr::FloatLit(..) | TypedExpr::StringLit(..)
    )
}
