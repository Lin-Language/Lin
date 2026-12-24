//! A tuple passed where a list is expected.
//!
//! A tuple's length is fixed, so a callee that adds to the list is refused. A callee that keeps the
//! list and writes nothing is given a list of its own, which may grow. Where the parameter's representation makes
//! the call copy the tuple, a callee that writes elements is refused, as the write would be lost.
//! A function that cannot be traced is accepted; growing the tuple there faults when it runs.

use super::{for_each_child, strip_coerce, value_name, ListCopy, ModIndex, Pass, Res, RuntimeCheck};
use lin_check::typed_ir::{TypedExpr, TypedStmt};
use lin_check::types::Type;
use lin_common::Diagnostic;
use std::collections::HashSet;

/// What a function does with the list it is given.
#[derive(Default, Clone, Copy)]
struct Effects {
    grows: bool,
    shrinks: bool,
    writes: bool,
    keeps: bool,
    /// It hands the list to a function that cannot be traced.
    passes_on: bool,
}

impl Effects {
    fn add(&mut self, other: Effects) {
        self.grows |= other.grows;
        self.shrinks |= other.shrinks;
        self.writes |= other.writes;
        self.keeps |= other.keeps;
        self.passes_on |= other.passes_on;
    }
}

struct Body {
    /// The bindings that are certainly the parameter.
    aliases: HashSet<usize>,
    /// The bindings of closures that hold it.
    holders: HashSet<usize>,
    found: Effects,
}

impl Body {
    fn must(&self, e: &TypedExpr) -> bool {
        match e {
            TypedExpr::LocalGet { slot, .. } => self.aliases.contains(slot),
            TypedExpr::Coerce { expr, .. } | TypedExpr::Block { expr, .. } => self.must(expr),
            _ => false,
        }
    }

    fn may(&self, e: &TypedExpr) -> bool {
        match e {
            TypedExpr::LocalGet { slot, .. } => self.aliases.contains(slot) || self.holders.contains(slot),
            TypedExpr::Coerce { expr, .. } | TypedExpr::Block { expr, .. } => self.may(expr),
            TypedExpr::If { then_br, else_br, .. } => self.may(then_br) || self.may(else_br),
            TypedExpr::Match { arms, .. } => arms.iter().any(|a| self.may(&a.body)),
            TypedExpr::Function { captures, .. } => captures.iter().any(|c| self.aliases.contains(&c.outer_slot)),
            _ => false,
        }
    }
}

impl<'a> Pass<'a> {
    /// What `func` does with its `idx`th argument. `seen` ends a recursion.
    fn list_effects(&self, key: &str, func: &TypedExpr, idx: usize, seen: &mut HashSet<(*const TypedExpr, usize)>) -> Effects {
        match self.resolve(key, func) {
            Res::Std(path, name) => {
                let Some((writes, keeps)) = crate::stdlib_effects::lookup(&path, &name) else { return Effects::default() };
                let resized = path == "std/array" && idx == 0;
                let grows = resized && matches!(name.as_str(), "push" | "insertAt");
                let shrinks = resized && matches!(name.as_str(), "pop" | "removeAt");
                Effects { grows, shrinks, writes: !grows && !shrinks && writes.contains(&idx), keeps: keeps.contains(&idx), passes_on: false }
            }
            Res::Def { func: def, module, bound, .. } => {
                let TypedExpr::Function { params, body, .. } = def else { return Effects::default() };
                let Some(p) = params.get(idx + bound) else { return Effects::default() };
                if !seen.insert((def as *const _, idx + bound)) {
                    return Effects::default();
                }
                let mut b = Body { aliases: HashSet::from([p.slot]), holders: HashSet::new(), found: Effects::default() };
                self.visit_body(&module, body, true, &mut b, seen);
                b.found
            }
            Res::Unknown => Effects { passes_on: true, ..Effects::default() },
        }
    }

    /// Record in `b` what `e` does with the parameter. `result` is whether `e` is a function's result.
    fn visit_body(&self, key: &str, e: &TypedExpr, result: bool, b: &mut Body, seen: &mut HashSet<(*const TypedExpr, usize)>) {
        if result && b.may(e) {
            b.found.keeps = true;
        }
        match e {
            TypedExpr::Coerce { expr, .. } => self.visit_body(key, expr, result, b, seen),
            TypedExpr::Return { value, .. } => self.visit_body(key, value, true, b, seen),
            TypedExpr::Block { stmts, expr, .. } => {
                for s in stmts {
                    match s {
                        TypedStmt::Val { slot, value, .. } => {
                            if b.must(value) {
                                b.aliases.insert(*slot);
                            } else if b.may(value) {
                                b.holders.insert(*slot);
                            }
                            self.visit_body(key, value, false, b, seen);
                        }
                        TypedStmt::Var { value, .. } => {
                            b.found.keeps |= b.may(value);
                            self.visit_body(key, value, false, b, seen);
                        }
                        TypedStmt::Destructure { value, .. } | TypedStmt::ArrayDestructure { value, .. } => self.visit_body(key, value, false, b, seen),
                        TypedStmt::Expr(x) => self.visit_body(key, x, false, b, seen),
                        _ => {}
                    }
                }
                self.visit_body(key, expr, result, b, seen);
            }
            TypedExpr::If { cond, then_br, else_br, .. } => {
                self.visit_body(key, cond, false, b, seen);
                self.visit_body(key, then_br, result, b, seen);
                self.visit_body(key, else_br, result, b, seen);
            }
            TypedExpr::Function { body, .. } => {
                let holds = b.may(e);
                self.visit_body(key, body, holds, b, seen);
            }
            TypedExpr::Call { func, args, .. } => {
                self.visit_body(key, func, false, b, seen);
                for (i, a) in args.iter().enumerate() {
                    if b.may(a) && !matches!(strip_coerce(a), TypedExpr::Function { .. }) {
                        let mut found = self.list_effects(key, func, i, seen);
                        // Only a callee certainly given the parameter certainly changes it.
                        if !b.must(a) {
                            found = Effects { keeps: found.keeps, passes_on: found.passes_on, ..Effects::default() };
                        }
                        b.found.add(found);
                    }
                    self.visit_body(key, a, false, b, seen);
                }
            }
            _ => {
                match e {
                    TypedExpr::IndexSet { object, value, .. } => {
                        b.found.writes |= b.must(object);
                        b.found.keeps |= b.may(value);
                    }
                    TypedExpr::LocalSet { value, .. } => b.found.keeps |= b.may(value),
                    TypedExpr::MakeArray { elements, .. } => b.found.keeps |= elements.iter().any(|x| b.may(x)),
                    TypedExpr::MakeObject { fields, computed_fields, .. } => {
                        b.found.keeps |= fields.iter().any(|(_, x)| b.may(x)) || computed_fields.iter().any(|(_, x)| b.may(x));
                    }
                    _ => {}
                }
                for_each_child(e, &mut |c| self.visit_body(key, c, false, b, seen));
            }
        }
    }

    /// Whether the call gives the callee a list of its own.
    pub(super) fn check_tuple_arg(&self, key: &str, ix: &ModIndex<'a>, func: &TypedExpr, idx: usize, arg: &TypedExpr, param: &Type, out: &mut Vec<Diagnostic>) -> bool {
        let inner = strip_coerce(arg);
        if matches!(inner, TypedExpr::MakeArray { .. }) {
            return false;
        }
        let tuple = inner.ty();
        let Type::FixedArray(elements) = &tuple else { return false };
        if elements.is_empty() {
            return false;
        }
        let Some(Type::Array(element)) = lin_check::compat::list_slot_for(&tuple, param) else { return false };
        let element = match (**element).clone() {
            Type::TypeVar(_) if elements.windows(2).all(|w| w[0] == w[1]) => elements[0].clone(),
            Type::TypeVar(_) => Type::Union(elements.clone()),
            e if e.contains_type_var() => return false,
            e => e,
        };
        let list = Type::Array(Box::new(element));
        let found = self.list_effects(key, func, idx, &mut HashSet::new());
        // A union parameter holds the tuple itself.
        let copied = matches!(param, Type::Array(_)) && crate::lower::tuple_argument_copied(&tuple, &list);
        let who = value_name(ix, inner);
        let callee = self.callee_name(key, func);
        let name = match self.resolve(key, func) {
            Res::Def { func: TypedExpr::Function { params, .. }, bound, .. } => {
                params.get(idx + bound).map_or_else(|| "list".to_string(), |p| format!("`{}`", p.name))
            }
            _ => "list".to_string(),
        };
        let refusal = if found.grows || found.shrinks {
            let change = if found.grows { "adds to" } else { "removes from" };
            Some(format!("{who} is a {tuple}, whose length is fixed, but {callee} {change} its {name} parameter"))
        } else if found.writes && copied {
            Some(format!(
                "{who} is a {tuple}, but {callee} writes an element of its {name} parameter, which holds a `{list}` copy of the tuple, so the write would not reach {who}"
            ))
        } else {
            None
        };
        if let Some(message) = refusal {
            let of = match inner {
                TypedExpr::LocalGet { slot, .. } => ix.names.get(slot).cloned().unwrap_or_else(|| "value".to_string()),
                _ => "value".to_string(),
            };
            out.push(
                Diagnostic::error(inner.span(), message)
                    .with_help(format!("pass a list of its own (`val list: {list} = {of}`); changes then reach the list, not {who}")),
            );
        } else if found.keeps && !found.writes && (copied || !found.passes_on) {
            // An untraceable function may write elements, which must reach a tuple the call would share.
            let copy = if copied { ListCopy::Converted } else { ListCopy::Spread };
            self.checks.borrow_mut().push(RuntimeCheck { span: inner.span(), to: list, shape: None, copy: Some(copy) });
            return true;
        }
        false
    }
}
