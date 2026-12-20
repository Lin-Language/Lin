//! Locals that hold a hidden record parameter's record and are later given other records.

use super::param_use::tail;
use super::Checker;
use crate::types::Type;
use crate::typed_ir::TypedExpr;
use lin_common::Diagnostic;
use lin_parse::ast::{ArrayElement, Expr, Pattern, Stmt};
use lin_parse::return_check::for_each_child;

/// The locals bound to one of `names` by `stmts`, added to `names`.
fn add_stmt_aliases(names: &mut Vec<String>, stmts: &[Stmt]) {
    for s in stmts {
        let (alias, value) = match s {
            Stmt::Val { pattern: Pattern::Ident(a, _), value, .. } | Stmt::Var { name: a, value, .. } => (a, value),
            _ => continue,
        };
        if matches!(value, Expr::Ident(n, _) if names.contains(n)) && !names.contains(alias) {
            names.push(alias.clone());
        }
    }
}

/// The locals bound to one of `names` in the blocks inside `e`, added to `names`.
fn add_aliases(names: &mut Vec<String>, e: &Expr) {
    if let Expr::Block(stmts, ..) = e {
        add_stmt_aliases(names, stmts);
    }
    for_each_child(e, &mut |c| add_aliases(names, c));
}

/// The values a local, or an alias of it, is given after its declaration, in the rest of its block:
/// what is assigned to it, stored at an index of it, or passed beside it to a call that takes it first.
fn mix_values(names: &[String], e: &Expr, out: &mut Vec<Expr>) {
    let is_local = |x: &Expr| matches!(x, Expr::Ident(n, _) if names.contains(n));
    let record_like = |x: &&Expr| matches!(tail(x), Expr::Object(..) | Expr::Ident(..) | Expr::If { .. } | Expr::Match { .. } | Expr::Call { .. });
    match e {
        Expr::Assign { target, value, .. } if names.contains(target) => out.push((**value).clone()),
        Expr::IndexAssign { object, value, .. } if is_local(object) => out.push((**value).clone()),
        Expr::Call { func, args, .. } if matches!(&**func, Expr::Ident(..)) && args.first().is_some_and(is_local) => {
            out.extend(args[1..].iter().filter(record_like).cloned())
        }
        Expr::DotCall { receiver, args, .. } if is_local(receiver) => out.extend(args.iter().flatten().filter(record_like).cloned()),
        _ => {}
    }
    for_each_child(e, &mut |c| mix_values(names, c, out));
}

/// The values the rest of a block gives the local `name`, or one of its aliases.
pub(super) fn mixes_of(name: &str, rest: &[Stmt], block_tail: &Expr) -> Vec<Expr> {
        let rest_exprs: Vec<&Expr> = rest
            .iter()
            .filter_map(|s| match s {
                Stmt::Val { value, .. } | Stmt::Var { value, .. } | Stmt::Replace { value, .. } => Some(value),
                Stmt::Expr(e) => Some(e),
                _ => None,
            })
            .chain(std::iter::once(block_tail))
            .collect();
        let mut names = vec![name.to_string()];
        let mut known = 0;
        while known != names.len() {
            known = names.len();
            add_stmt_aliases(&mut names, rest);
            for e in &rest_exprs {
                add_aliases(&mut names, e);
            }
        }
        let mut out = Vec::new();
        for e in rest_exprs {
            mix_values(&names, e, &mut out);
        }
    out
}

impl Checker {
    /// Before a `var`, or a `val` bound to an array literal, is checked inside a function with a
    /// hidden record parameter: collect what the rest of the block gives that local.
    pub(crate) fn note_local_mix(&mut self, stmt: &Stmt, rest: &[Stmt], block_tail: &Expr) {
        self.local_mix.clear();
        if !crate::compat::in_hidden_record_fn() {
            return;
        }
        let name = match stmt {
            Stmt::Var { name, type_ann: None, .. } => name,
            Stmt::Val { pattern: Pattern::Ident(name, _), type_ann: None, value: Expr::Array(..), .. } => name,
            _ => return,
        };
        self.local_mix = mixes_of(name, rest, block_tail);
    }

    /// The initialiser of an unannotated local. One that holds a hidden parameter's record and is later
    /// given other records (`mix`) is checked against the join of the two.
    pub(crate) fn infer_local_initialiser(&mut self, value: &Expr, mix: &[Expr]) -> Result<(TypedExpr, Option<Type>), Diagnostic> {
        match self.mixed_local_type(value, mix) {
            Some(joined) => Ok((self.check_expr(value, &joined)?, Some(joined))),
            None => Ok((self.infer_expr(value)?, None)),
        }
    }

    /// The type `value` has when it is a hidden parameter's record, an element of an array of them, or
    /// an array literal of those, read from the names it uses without checking it.
    fn hidden_shape(&self, value: &Expr) -> Option<Type> {
        match tail(value) {
            Expr::Ident(n, _) => self.env.lookup(n).map(|i| i.ty.clone()),
            Expr::Index { object, .. } => match self.hidden_shape(object)? {
                Type::Array(e) => Some(*e),
                _ => None,
            },
            Expr::Array(elems, ..) => {
                let mut id = None;
                for el in elems {
                    let (shape, spread) = match el {
                        ArrayElement::Expr(x) => (self.hidden_shape(x)?, false),
                        ArrayElement::Spread(x) => (self.hidden_shape(x)?, true),
                    };
                    let this = match shape {
                        Type::TypeVar(t) if !spread => t,
                        Type::Array(e) if spread => match *e {
                            Type::TypeVar(t) => t,
                            _ => return None,
                        },
                        _ => return None,
                    };
                    if *id.get_or_insert(this) != this {
                        return None;
                    }
                }
                id.map(|t| Type::Array(Box::new(Type::TypeVar(t))))
            }
            _ => None,
        }
    }

    /// The type of a local that holds a hidden parameter's record (or an array of them) and is later given the records `mix`: the join of the two, so the caller's record stays shared.
    /// `None` when the local only ever holds the parameter's own records.
    fn mixed_local_type(&self, value: &Expr, mix: &[Expr]) -> Option<Type> {
        if mix.is_empty() {
            return None;
        }
        let joined = self.join_hidden(&self.hidden_shape(value)?, mix)?;
        Some(joined)
    }

    fn join_hidden(&self, ty: &Type, mix: &[Expr]) -> Option<Type> {
        match ty {
            Type::TypeVar(id) => {
                if !crate::compat::is_rigid_type_param(*id) {
                    return None;
                }
                let Some(Type::Object { fields, .. }) = crate::compat::record_bound(*id) else { return None };
                let declared = Type::object_sealing(fields);
                let mut members: Vec<Type> = Vec::new();
                for e in mix {
                    self.mix_members(e, *id, &declared, &mut members);
                }
                if members.is_empty() {
                    return None;
                }
                let mut all = vec![Type::TypeVar(*id)];
                for m in members {
                    if !all.contains(&m) {
                        all.push(m);
                    }
                }
                Some(Type::flatten_union(all))
            }
            Type::Array(e) => self.join_hidden(e, mix).map(|j| Type::Array(Box::new(j))),
            _ => None,
        }
    }

    fn mix_members(&self, e: &Expr, id: u32, declared: &Type, out: &mut Vec<Type>) {
        match tail(e) {
            Expr::Object(..) => out.push(declared.clone()),
            Expr::Ident(n, _) => match self.env.lookup(n).map(|i| &i.ty) {
                Some(Type::TypeVar(other)) if *other == id => {}
                Some(t @ Type::TypeVar(other)) if crate::compat::record_bound(*other).is_some() => out.push(t.clone()),
                Some(t @ (Type::Object { .. } | Type::Named(_))) => out.push(t.clone()),
                Some(_) => {}
                None => out.push(declared.clone()),
            },
            Expr::Call { func, .. } => {
                if let Expr::Ident(f, _) = &**func {
                    if let Some(Type::Function { ret, .. }) = self.env.lookup(f).map(|i| &i.ty) {
                        if matches!(&**ret, Type::Object { .. } | Type::Named(_)) {
                            out.push((**ret).clone());
                        }
                    }
                }
            }
            Expr::If { then_branch, else_branch, .. } => {
                self.mix_members(&**then_branch, id, declared, out);
                self.mix_members(&**else_branch, id, declared, out);
            }
            Expr::Match { arms, .. } => arms.iter().for_each(|a| self.mix_members(&a.body, id, declared, out)),
            _ => {}
        }
    }
}
