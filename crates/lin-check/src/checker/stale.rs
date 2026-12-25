//! Narrowings that a later operand of their condition may have undone.
//!
//! `x != null && f()` keeps `x` narrowed where `f` might set `x` to null: refusing it would refuse
//! correct programs. Where the operand certainly leaves another kind of value there, the fact is
//! dropped, so a use that needs it is a type error. Where it only may, the fact is kept and marked
//! `unsure`, and each read made under it tests the value and faults if it no longer fits. Where
//! nothing can have written the place, neither happens.

use super::expr::{HeldFact, IndexKey, NarrowPlace, NarrowTest, PlacePath, Side};
use super::Checker;
use crate::typed_ir::{for_each_child, TypedExpr, TypedPattern, TypedStmt};
use crate::types::Type;
use lin_common::Span;
use lin_parse::ast::{BinOp, Expr, Module, Stmt};
use std::collections::{HashMap, HashSet};

/// A variable, or a field reached from one by names.
#[derive(Clone, PartialEq, Debug)]
pub(crate) enum Root {
    Slot(usize),
    Param(usize),
}

pub(crate) type Place = (Root, Vec<String>);

/// The places an expression certainly leaves holding a value of the given type.
pub(crate) type Writes = Vec<(Place, Type)>;

impl Checker {
    /// The facts of `chain` as they stand just after being applied: for `facts_lost`.
    pub(crate) fn held_facts(&mut self, chain: &[NarrowTest], entering_then: bool) -> Vec<HeldFact> {
        chain
            .iter()
            .map(|f| {
                let slot = match &f.place {
                    NarrowPlace::Ident(name) => self.env.lookup(name).map(|i| i.slot),
                    NarrowPlace::Index(_) => None,
                };
                let path = match &f.place {
                    NarrowPlace::Ident(name) => PlacePath::Root(name.clone()),
                    NarrowPlace::Index(path) => path.clone(),
                };
                let index = self.live_index_fact(&path).map(|ty| (path.clone(), ty));
                let known = self.known_place(&path);
                let closure_written = matches!(&f.place, NarrowPlace::Ident(name)
                    if self.closure_assigned.contains(name) && self.env.lookup(name).is_some_and(|i| i.mutable));
                HeldFact { place: f.place.clone(), slot, index, closure_written, known, narrowed: f.narrowed_to(entering_then).cloned() }
            })
            .collect()
    }

    fn known_place(&mut self, path: &PlacePath) -> Option<Place> {
        match path {
            PlacePath::Root(name) => Some((Root::Slot(self.env.lookup(name)?.slot), Vec::new())),
            PlacePath::Index(base, IndexKey::StrLit(key)) => {
                let (root, mut keys) = self.known_place(base)?;
                keys.push(key.clone());
                Some((root, keys))
            }
            PlacePath::Index(..) => None,
        }
    }

    /// The places of `held` that `operand`, checked since `mark`, may have changed, each with
    /// whether it certainly did.
    pub(crate) fn facts_lost(&self, held: Vec<HeldFact>, mark: usize, operand: &TypedExpr) -> Vec<(NarrowPlace, bool)> {
        let mut writes = Writes::new();
        self.certain_writes(operand, &mut writes);
        // A closure that assigns the variable may be defined further on, and reach here as a value.
        let may_write = !self.writes_nothing(operand);
        held.into_iter()
            .filter(|h| {
                (may_write && h.closure_written)
                    || h.slot.is_some_and(|slot| self.env.widened_since(mark, slot))
                    || h.index.as_ref().is_some_and(|(path, ty)| self.live_index_fact(path).as_ref() != Some(ty))
            })
            .map(|h| {
                let certain = h.known.as_ref().zip(h.narrowed.as_ref()).is_some_and(|(place, narrowed)| {
                    writes.iter().any(|(at, value)| {
                        at == place && !self.flat_union_members(value).iter().any(|v| self.types_compatible(v, narrowed))
                    })
                });
                (h.place, certain)
            })
            .collect()
    }

    pub(crate) fn live_index_fact(&self, path: &PlacePath) -> Option<Type> {
        let latest = self.index_narrowings.iter().rev().find(|n| n.path == *path)?;
        latest.dropped.is_none().then(|| latest.ty.clone())
    }

    /// Apply to `facts` what the right operand of the `&&`/`||` at `span` did to them on the side
    /// that ran it: drop what it certainly made false and mark what it may have.
    pub(crate) fn forget_lost(&self, facts: &mut [NarrowTest], span: Span, side: Side) {
        let Some(lost) = self.condition_lost.get(&span) else { return };
        let then = matches!(side, Side::Then);
        for f in facts {
            let Some((_, certain)) = lost.iter().find(|(place, _)| *place == f.place) else { continue };
            if *certain {
                f.forget(then);
            } else {
                f.unsure[usize::from(then)] = true;
            }
        }
    }

    /// What calling `function`, a function literal, certainly writes before it returns.
    pub(crate) fn writes_of_function(&self, function: &TypedExpr) -> Writes {
        let TypedExpr::Function { params, body, .. } = function else { return Writes::new() };
        let mut writes = Writes::new();
        self.certain_writes(body, &mut writes);
        for ((root, _), _) in &mut writes {
            if let Root::Slot(slot) = root {
                if let Some(i) = params.iter().position(|p| p.slot == *slot) {
                    *root = Root::Param(i);
                }
            }
        }
        // Assigning a parameter itself changes nothing of the caller's.
        writes.retain(|((root, keys), _)| !(matches!(root, Root::Param(_)) && keys.is_empty()));
        writes
    }

    /// Follow `expr` in the order it runs, keeping in `writes` what it has certainly written and not
    /// since possibly overwritten. `false` once it may have returned, after which nothing is certain.
    fn certain_writes(&self, expr: &TypedExpr, writes: &mut Writes) -> bool {
        match expr {
            TypedExpr::Function { .. } => true,
            TypedExpr::Return { .. } => false,
            TypedExpr::LocalSet { slot, value, .. } => {
                let running = self.certain_writes(value, writes);
                if running {
                    writes.retain(|((root, _), _)| *root != Root::Slot(*slot));
                    writes.push(((Root::Slot(*slot), Vec::new()), value.ty()));
                }
                running
            }
            TypedExpr::IndexSet { object, key, value, .. } => {
                let running = [object, key, value].into_iter().all(|e| self.certain_writes(e, writes));
                if !running {
                    return false;
                }
                match (written_place(object), key.as_ref()) {
                    (Some((root, mut keys)), TypedExpr::StringLit(k, ..)) => {
                        keys.push(k.clone());
                        // Another name may be the same record.
                        writes.retain(|((_, at), _)| at.last() != Some(k));
                        writes.push(((root, keys), value.ty()));
                    }
                    _ => writes.clear(),
                }
                true
            }
            TypedExpr::Call { func, args, partial, .. } => {
                if !std::iter::once(func.as_ref()).chain(args).all(|e| self.certain_writes(e, writes)) {
                    return false;
                }
                if self.call_writes_nothing(expr) {
                    return true;
                }
                writes.clear();
                let summary = match func.as_ref() {
                    TypedExpr::LocalGet { slot, .. } => self.function_writes.get(slot).cloned().unwrap_or_default(),
                    literal => self.writes_of_function(literal),
                };
                if !*partial {
                    for ((root, keys), value) in summary {
                        let place = match root {
                            Root::Slot(slot) => Some((Root::Slot(slot), keys)),
                            Root::Param(i) => args.get(i).and_then(written_place).map(|(root, mut base)| {
                                base.extend(keys);
                                (root, base)
                            }),
                        };
                        if let Some(place) = place {
                            writes.push((place, value));
                        }
                    }
                }
                true
            }
            TypedExpr::If { cond, then_br, else_br, .. } => {
                if !self.certain_writes(cond, writes) {
                    return false;
                }
                self.after_choice([then_br.as_ref(), else_br.as_ref()], writes)
            }
            TypedExpr::Match { scrutinee, .. } => {
                if !self.certain_writes(scrutinee, writes) {
                    return false;
                }
                let mut parts = Vec::new();
                for_each_child(expr, &mut |c| parts.push(c));
                self.after_choice(parts.into_iter().skip(1), writes)
            }
            TypedExpr::BinaryOp { left, op: BinOp::And | BinOp::Or, right, .. } => {
                self.certain_writes(left, writes) && self.after_choice([right.as_ref()], writes)
            }
            TypedExpr::Block { stmts, expr, .. } => {
                for stmt in stmts {
                    let running = match stmt {
                        TypedStmt::Val { value, .. }
                        | TypedStmt::Var { value, .. }
                        | TypedStmt::Destructure { value, .. }
                        | TypedStmt::ArrayDestructure { value, .. } => self.certain_writes(value, writes),
                        TypedStmt::Expr(e) => self.certain_writes(e, writes),
                        _ => true,
                    };
                    if !running {
                        return false;
                    }
                }
                self.certain_writes(expr, writes)
            }
            _ => {
                let mut running = true;
                for_each_child(expr, &mut |c| running = running && self.certain_writes(c, writes));
                running
            }
        }
    }

    /// After parts of which any or none may run.
    fn after_choice<'a>(&self, parts: impl IntoIterator<Item = &'a TypedExpr>, writes: &mut Writes) -> bool {
        for part in parts {
            if returns(part) {
                return false;
            }
            if !self.writes_nothing(part) {
                writes.clear();
            }
        }
        true
    }

    /// The test a read under an unsure narrowing makes: fault unless `held`, a read of the place at
    /// its declared type, is still of the `narrowed` type. `None` where the two admit the same values.
    pub(crate) fn still_narrowed(&self, held: &TypedExpr, narrowed: &Type, place: &str, cause: &str, span: Span) -> Option<TypedExpr> {
        let declared = held.ty();
        let kept = self.flat_union_members(narrowed);
        let members = self.flat_union_members(&declared);
        let excluded: Vec<Type> = members.iter().filter(|m| !kept.iter().any(|k| self.same_spelled_out(m, k))).cloned().collect();
        let dynamic = members.iter().any(|m| m.is_any_val() || matches!(m, Type::TypeVar(_)));
        if excluded.is_empty() && !dynamic {
            return None;
        }
        // A scalar ruled out is told from what was kept by its kind, which is the cheaper test.
        let by_kind = !dynamic
            && excluded.iter().all(|e| {
                (*e == Type::Null || *e == Type::Str || *e == Type::Bool || e.is_numeric())
                    && !kept.iter().any(|k| self.types_compatible(k, e) || self.types_compatible(e, k))
            });
        let fault = TypedExpr::Fault {
            message: format!(
                "Runtime error: `{place}` was tested, then changed {cause}, and no longer holds {narrowed}; bind it to a `val` and test that"
            ),
            span,
        };
        let null = TypedExpr::NullLit(span);
        let (tested, on_match, otherwise) = if by_kind { (excluded, fault, null) } else { (kept, null, fault) };
        Some(tested.into_iter().fold(otherwise, |otherwise, ty| {
            let pattern = if matches!(&ty, Type::Object { fields, .. } if !fields.is_empty()) || matches!(ty, Type::Named(_)) {
                let mut named_defs = Vec::new();
                crate::checker::call::collect_named_defs(&self.env, &ty, &mut std::collections::HashSet::new(), &mut named_defs);
                TypedPattern::TypeCheckDeep(ty, named_defs, span)
            } else {
                TypedPattern::TypeCheck(ty, span)
            };
            TypedExpr::If {
                cond: Box::new(TypedExpr::Is { expr: Box::new(held.clone()), pattern, span }),
                then_br: Box::new(on_match.clone()),
                else_br: Box::new(otherwise),
                result_type: Type::Null,
                span,
            }
        }))
    }

    /// `read`, after the test of `still_narrowed`.
    pub(crate) fn checked_read(&self, held: &TypedExpr, narrowed: &Type, place: &str, cause: &str, read: TypedExpr, span: Span) -> TypedExpr {
        match self.still_narrowed(held, narrowed, place, cause, span) {
            Some(test) => TypedExpr::Block { ty: read.ty(), stmts: vec![TypedStmt::Expr(test)], expr: Box::new(read), span },
            None => read,
        }
    }
}

/// The names that a function literal somewhere in `module` assigns.
pub(crate) fn assigned_in_functions(module: &Module) -> HashSet<String> {
    fn walk(expr: &Expr, out: &mut HashMap<String, Vec<u32>>) {
        match expr {
            Expr::Function { body, .. } => super::helpers::collect_assignments(body, out),
            _ => lin_parse::return_check::for_each_child(expr, &mut |c| walk(c, out)),
        }
    }
    let mut out = HashMap::new();
    for stmt in &module.statements {
        match stmt {
            Stmt::Val { value, .. } | Stmt::Var { value, .. } | Stmt::Replace { value, .. } => walk(value, &mut out),
            Stmt::Expr(e) => walk(e, &mut out),
            _ => {}
        }
    }
    out.into_keys().collect()
}

/// The record `expr` names, as a variable and the fields read from it.
fn written_place(expr: &TypedExpr) -> Option<Place> {
    let field = |object: &TypedExpr, name: &str| {
        let (root, mut keys) = written_place(object)?;
        keys.push(name.to_string());
        Some((root, keys))
    };
    match expr {
        TypedExpr::LocalGet { slot, .. } => Some((Root::Slot(*slot), Vec::new())),
        TypedExpr::Coerce { expr, .. } => written_place(expr),
        TypedExpr::FieldGet { object, field: f, .. } => field(object, f),
        TypedExpr::Index { object, key, .. } => match key.as_ref() {
            TypedExpr::StringLit(k, ..) => field(object, k),
            _ => None,
        },
        _ => None,
    }
}

fn returns(expr: &TypedExpr) -> bool {
    match expr {
        TypedExpr::Function { .. } => false,
        TypedExpr::Return { .. } => true,
        _ => {
            let mut found = false;
            for_each_child(expr, &mut |c| found = found || returns(c));
            found
        }
    }
}
