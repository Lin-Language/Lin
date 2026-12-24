//! A record put into a list or map of a tagged union is copied, so a later write through the name it
//! was stored under does not reach the stored value. This warns at such a write.

use super::Checker;
use crate::typed_ir::{for_each_child, TypedExpr, TypedStmt};
use crate::types::Type;
use lin_common::{Diagnostic, Span};
use std::collections::HashMap;

/// A name whose value has been copied into a container, and where.
type Stored = HashMap<usize, (Span, &'static str)>;

#[derive(Default)]
struct Walk {
    /// The `std/array` functions that store their last argument, by slot.
    stores: HashMap<usize, &'static str>,
    /// The `std/iter` functions, whose callbacks may run more than once.
    repeats: Vec<usize>,
    /// Names declared as a record, which a tagged union can only hold a copy of.
    records: HashMap<usize, String>,
    /// Inside the second run of a repeated callback, where no callback is run a second time.
    repeating: bool,
    /// What was stored at the end of each repeated callback, by its body, which its next run starts
    /// from.
    ends: HashMap<Span, Stored>,
    warnings: Vec<Diagnostic>,
}

fn peeled(e: &TypedExpr) -> &TypedExpr {
    match e {
        TypedExpr::Coerce { expr, .. } => peeled(expr),
        other => other,
    }
}

fn named(e: &TypedExpr) -> Option<usize> {
    match peeled(e) {
        TypedExpr::LocalGet { slot, .. } => Some(*slot),
        _ => None,
    }
}

/// Whether what a list or map of type `container` holds is a tagged union's node.
fn holds_nodes(container: &Type) -> bool {
    match container {
        Type::Array(elem) => Type::sum_type_or_null(elem),
        Type::Map { value, .. } => Type::sum_type_or_null(value),
        _ => false,
    }
}

impl Checker {
    pub(crate) fn stored_copy_warnings(&self, statements: &[TypedStmt]) -> Vec<Diagnostic> {
        let mut walk = Walk::default();
        let mut stored = Stored::new();
        for s in statements {
            self.walk_stmt(s, &mut stored, &mut walk);
        }
        walk.warnings
    }

    fn declare(&self, slot: usize, name: Option<&str>, ty: &Type, stored: &mut Stored, walk: &mut Walk) {
        stored.remove(&slot);
        let record = matches!(ty, Type::Object { .. })
            || matches!(ty, Type::Named(_) if matches!(self.resolve_named_body(ty), Some(Type::Object { .. })));
        match name {
            Some(name) if record => walk.records.insert(slot, name.to_string()),
            _ => walk.records.remove(&slot),
        };
    }

    fn walk_stmt(&self, s: &TypedStmt, stored: &mut Stored, walk: &mut Walk) {
        match s {
            TypedStmt::Import { path, bindings, .. } => {
                for b in bindings {
                    match (path.as_str(), b.name.as_str()) {
                        ("std/array", "push") => walk.stores.insert(b.slot, "push"),
                        ("std/array", "set") => walk.stores.insert(b.slot, "set"),
                        ("std/array", "insertAt") => walk.stores.insert(b.slot, "insertAt"),
                        ("std/iter", _) => {
                            walk.repeats.push(b.slot);
                            None
                        }
                        _ => None,
                    };
                }
            }
            TypedStmt::Val { slot, name, value, ty, .. } | TypedStmt::Var { slot, name, value, ty, .. } => {
                self.walk_copies(value, stored, walk);
                self.declare(*slot, name.as_deref(), ty, stored, walk);
            }
            TypedStmt::Destructure { value, .. } | TypedStmt::ArrayDestructure { value, .. } => {
                self.walk_copies(value, stored, walk)
            }
            TypedStmt::Expr(e) => self.walk_copies(e, stored, walk),
            TypedStmt::ForeignImport { .. } => {}
        }
    }

    /// The body of a function. A repeated one outside any other is run twice, so that what one run
    /// stored is there for the next; a repeated one inside it starts each run from where its last
    /// ended. No body is walked more than twice.
    fn walk_function(&self, f: &TypedExpr, repeated: bool, stored: &mut Stored, walk: &mut Walk) {
        let TypedExpr::Function { params, body, .. } = f else { return };
        let outermost = repeated && !walk.repeating;
        for run in 0..if outermost { 2 } else { 1 } {
            walk.repeating |= run == 1;
            let mut inside = stored.clone();
            if let Some(last) = walk.ends.get(&body.span()).filter(|_| repeated) {
                inside.extend(last.iter().map(|(slot, at)| (*slot, *at)));
            }
            for p in params {
                self.declare(p.slot, Some(&p.name), &p.ty, &mut inside, walk);
            }
            self.walk_copies(body, &mut inside, walk);
            if repeated {
                walk.ends.insert(body.span(), inside.clone());
            }
            stored.extend(inside);
        }
        if outermost {
            walk.repeating = false;
        }
    }

    /// Branches taken from the same point: what either stored is stored after, unless it left.
    fn walk_branches(&self, branches: &[(Option<&TypedExpr>, &TypedExpr)], stored: &mut Stored, walk: &mut Walk) {
        let before = stored.clone();
        for (guard, body) in branches {
            let mut inside = before.clone();
            if let Some(g) = guard {
                self.walk_copies(g, &mut inside, walk);
            }
            self.walk_copies(body, &mut inside, walk);
            if body.ty() != Type::Never {
                stored.extend(inside);
            }
        }
    }

    fn walk_copies(&self, e: &TypedExpr, stored: &mut Stored, walk: &mut Walk) {
        match e {
            TypedExpr::Block { stmts, expr, .. } => {
                for s in stmts {
                    self.walk_stmt(s, stored, walk);
                }
                self.walk_copies(expr, stored, walk);
            }
            TypedExpr::If { cond, then_br, else_br, .. } => {
                self.walk_copies(cond, stored, walk);
                self.walk_branches(&[(None, then_br), (None, else_br)], stored, walk);
            }
            TypedExpr::Match { scrutinee, arms, .. } => {
                self.walk_copies(scrutinee, stored, walk);
                let arms: Vec<_> = arms.iter().map(|a| (a.guard.as_ref(), &a.body)).collect();
                self.walk_branches(&arms, stored, walk);
            }
            TypedExpr::Function { .. } => self.walk_function(e, false, stored, walk),
            TypedExpr::LocalSet { slot, value, .. } => {
                self.walk_copies(value, stored, walk);
                stored.remove(slot);
            }
            TypedExpr::Call { func, args, .. } => {
                self.walk_copies(func, stored, walk);
                let callee = named(func);
                let repeated = callee.is_some_and(|s| walk.repeats.contains(&s));
                for a in args {
                    match a {
                        TypedExpr::Function { .. } => self.walk_function(a, repeated, stored, walk),
                        _ => self.walk_copies(a, stored, walk),
                    }
                }
                if let Some(op) = callee.and_then(|s| walk.stores.get(&s).copied()) {
                    if let (Some(list), Some(value)) = (args.first(), args.last()) {
                        self.store(&peeled(list).ty(), value, op, stored, walk);
                    }
                }
            }
            TypedExpr::IndexSet { object, key, value, obj_ty, span } => {
                self.walk_copies(object, stored, walk);
                self.walk_copies(key, stored, walk);
                self.walk_copies(value, stored, walk);
                if let Some(slot) = named(object) {
                    if let (Some((at, op)), Some(name)) = (stored.get(&slot), walk.records.get(&slot)) {
                        if !walk.warnings.iter().any(|w| w.span == *span) {
                            let mut warning = Diagnostic::warning(
                                *span,
                                format!("this write does not reach the value {op} stored: `{name}` was copied there, because it went into a tagged union"),
                            )
                            .with_help(format!("write to `{name}` before storing it, or write through the stored element"));
                            warning.notes.push((*at, format!("`{name}` is copied here")));
                            walk.warnings.push(warning);
                        }
                    }
                }
                self.store(obj_ty, value, "the assignment", stored, walk);
            }
            _ => for_each_child(e, &mut |c| self.walk_copies(c, stored, walk)),
        }
    }

    fn store(&self, container: &Type, value: &TypedExpr, op: &'static str, stored: &mut Stored, walk: &mut Walk) {
        let Some(slot) = named(value) else { return };
        if holds_nodes(container) && walk.records.contains_key(&slot) {
            stored.insert(slot, (value.span(), op));
        }
    }
}
