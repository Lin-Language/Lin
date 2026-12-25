//! Maps that nothing else can refer to: a `val` or `var` local to a function or block that only ever
//! holds maps built for it, and whose every use reads or writes entries, or returns it. Such a map is
//! not the map behind any other expression, so a loop may walk another map while it writes this one.

use std::collections::HashSet;

use lin_check::typed_ir::{TypedExpr, TypedModule, TypedStmt};

use crate::container_safety::for_each_child;

/// How the collection sees the bindings of the module.
pub(super) trait Names {
    /// Whether `func` is a standard library reader that keeps no hold of the map it is given.
    fn reads_only(&self, func: &TypedExpr) -> bool;
    /// Whether every call of `func` returns a map built for that call.
    fn returns_new_map(&self, func: &TypedExpr) -> bool;
}

/// Whether `e` builds a map of its own.
pub(super) fn builds_map(e: &TypedExpr, names: &dyn Names) -> bool {
    match e {
        TypedExpr::MakeObject { .. } => true,
        TypedExpr::Coerce { expr, .. } => builds_map(expr, names),
        TypedExpr::Call { func, partial: false, .. } => names.returns_new_map(func),
        _ => false,
    }
}

fn slot_of(e: &TypedExpr) -> Option<usize> {
    match e {
        TypedExpr::LocalGet { slot, .. } => Some(*slot),
        TypedExpr::Coerce { expr, .. } => slot_of(expr),
        _ => None,
    }
}

struct Collect<'a> {
    names: &'a dyn Names,
    /// Bindings declared with a new map, and the function depth of the declaration.
    declared: std::collections::HashMap<usize, u32>,
    /// Bindings used some other way. A slot may name several bindings (specialised copies of one
    /// function), so one such use rules out all of them.
    other: HashSet<usize>,
}

impl Collect<'_> {
    /// `result` is set where the value of `e` is what the enclosing function returns.
    fn visit(&mut self, e: &TypedExpr, depth: u32, result: bool) {
        match e {
            TypedExpr::LocalGet { slot, .. } => {
                if !(result && self.declared.get(slot) == Some(&depth)) {
                    self.other.insert(*slot);
                }
            }
            TypedExpr::LocalSet { slot, value, .. } => {
                if !builds_map(value, self.names) {
                    self.other.insert(*slot);
                }
                self.visit(value, depth, false);
            }
            TypedExpr::Function { body, .. } => self.visit(body, depth + 1, true),
            TypedExpr::Coerce { expr, .. } => self.visit(expr, depth, result),
            TypedExpr::Return { value, .. } => self.visit(value, depth, true),
            TypedExpr::If { then_br, else_br, .. } => for_each_child(e, &mut |child| {
                let branch = std::ptr::eq(child, then_br.as_ref()) || std::ptr::eq(child, else_br.as_ref());
                self.visit(child, depth, result && branch);
            }),
            TypedExpr::Block { stmts, expr, .. } => {
                for stmt in stmts.iter() {
                    self.stmt(stmt, depth);
                }
                self.visit(expr, depth, result);
            }
            TypedExpr::IndexSet { object, key, value, .. } => {
                self.entry_of(object, depth);
                self.visit(key, depth, false);
                self.visit(value, depth, false);
            }
            TypedExpr::Index { object, key, .. } => {
                self.entry_of(object, depth);
                self.visit(key, depth, false);
            }
            TypedExpr::FieldGet { object, .. } => self.entry_of(object, depth),
            TypedExpr::Call { func, args, partial: false, .. } if args.len() == 1 && self.names.reads_only(func) => {
                self.entry_of(&args[0], depth);
            }
            _ => for_each_child(e, &mut |child| self.visit(child, depth, false)),
        }
    }

    /// A map whose entries are read or written, which does not let the map itself go anywhere.
    fn entry_of(&mut self, object: &TypedExpr, depth: u32) {
        if slot_of(object).is_none() {
            self.visit(object, depth, false);
        }
    }

    fn stmt(&mut self, stmt: &TypedStmt, depth: u32) {
        match stmt {
            TypedStmt::Val { slot, value, .. } | TypedStmt::Var { slot, value, .. } => {
                if builds_map(value, self.names) {
                    self.declared.insert(*slot, depth);
                } else {
                    self.other.insert(*slot);
                }
                self.visit(value, depth, false);
            }
            TypedStmt::Destructure { value, .. } | TypedStmt::ArrayDestructure { value, .. } | TypedStmt::Expr(value) => {
                self.visit(value, depth, false)
            }
            TypedStmt::Import { .. } | TypedStmt::ForeignImport { .. } => {}
        }
    }
}

/// The private maps of `module`. A top-level binding never counts: another module may name it.
pub(super) fn private_maps(module: &TypedModule, names: &dyn Names) -> HashSet<usize> {
    let mut collect = Collect { names, declared: Default::default(), other: Default::default() };
    for stmt in &module.statements {
        collect.stmt(stmt, 0);
        if let TypedStmt::Val { slot, .. } | TypedStmt::Var { slot, .. } = stmt {
            collect.other.insert(*slot);
        }
    }
    collect.declared.keys().filter(|slot| !collect.other.contains(slot)).copied().collect()
}
