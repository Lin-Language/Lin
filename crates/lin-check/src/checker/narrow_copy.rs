//! A union member that a `match` arm narrows to a type with narrower parts (issue #1238).
//!
//! The value keeps the member's layout and may be written at the member's types, so the arm reads a
//! copy made at the tested type when it is entered. The runtime shares instead where the value was
//! declared with exactly that type, and marks a copy read-only. No copy is made where the arm only
//! reads fields that are safe to read from the value itself.

use super::Checker;
use crate::typed_ir::{for_each_child_mut, TypedExpr, TypedPattern, TypedStmt};
use crate::types::Type;
use lin_common::{Diagnostic, Span};
use lin_parse::ast::Expr;

/// The test of one arm whose narrowed name may need a copy.
#[derive(Clone)]
pub(crate) struct NarrowCopy {
    slot: usize,
    held: Type,
    tested: Type,
    /// The members the test can select.
    members: Vec<Type>,
}

impl Checker {
    pub(crate) fn narrow_copy(&self, slot: usize, held: &Type, tested: &Type) -> Option<NarrowCopy> {
        let resolved = |t: &Type| self.resolve_named_body(t).unwrap_or_else(|| t.clone());
        let Type::Union(all) = resolved(held) else { return None };
        let dynamic = |m: &Type| {
            let r = resolved(m);
            r.is_any_val() || matches!(r, Type::TypeVar(_))
        };
        if held.is_any_val() || all.iter().any(dynamic) {
            return None;
        }
        let target = resolved(tested);
        // The kinds of member whose values can pass the test.
        let selects: fn(&Type) -> bool = match &target {
            Type::Object { .. } | Type::Map { .. } => |m| matches!(m, Type::Object { .. } | Type::Map { .. }),
            Type::Array(_) | Type::FixedArray(_) => |m| matches!(m, Type::Array(_) | Type::FixedArray(_)),
            _ => return None,
        };
        let members: Vec<Type> = all.iter().map(resolved).filter(|m| selects(m)).collect();
        if members.iter().any(|m| self.same_spelled_out(m, &target, &mut Vec::new())) {
            return None;
        }
        let tag_differs = |m: &Type| {
            let (Type::Object { fields, .. }, Type::Object { fields: wanted, .. }) = (m, &target) else { return false };
            wanted.iter().any(|(k, w)| match (w, fields.get(k)) {
                (Type::StrLit(a), Some(Type::StrLit(b))) => a != b,
                (Type::IntLit(a), Some(Type::IntLit(b))) => a != b,
                _ => false,
            })
        };
        let members: Vec<Type> = members.into_iter().filter(|m| !tag_differs(m)).collect();
        // Records in a boxed union are held by reference and read by name, so an alias of the narrowed
        // name writes the caller's record; a sum's are laid out in the node.
        let records = members.iter().all(|m| matches!(m, Type::Object { .. })) && matches!(target, Type::Object { .. });
        if records && !Type::sum_type_eligible(&resolved(held).without_null().unwrap_or_else(|| resolved(held))) {
            return None;
        }
        if members.is_empty() {
            return None;
        }
        Some(NarrowCopy { slot, held: held.clone(), tested: tested.clone(), members })
    }

    /// The copy `name` is read from, if it is one of the narrowed names being checked.
    pub(crate) fn copied_name(&self, name: &str) -> Option<&NarrowCopy> {
        let info = self.env.lookup(name)?;
        self.narrow_copied.iter().rev().find(|c| c.slot == info.slot && c.tested == info.ty)
    }

    /// The member type a write through `name` is made at, where the union holds that member by
    /// reference.
    pub(crate) fn written_member(&self, name: &str) -> Option<Type> {
        let copy = self.copied_name(name)?;
        let held = self.resolve_named_body(&copy.held).unwrap_or_else(|| copy.held.clone());
        let [member] = copy.members.as_slice() else { return None };
        (!Type::sum_type_eligible(&held.without_null().unwrap_or(held))).then(|| member.clone())
    }

    /// Refuse a write to a nested place under a copied name, which would only reach the copy.
    pub(crate) fn refuse_copy_write(&self, object: &Expr, span: Span) -> Result<(), Diagnostic> {
        let mut root = object;
        let mut field = None;
        while let Expr::Index { object, key, .. } = root {
            field = Some(match key.as_ref() {
                Expr::StringLit(k, _) => k.as_str(),
                _ => return Ok(()),
            });
            root = object;
        }
        let (Some(field), Expr::Ident(name, _)) = (field, root) else { return Ok(()) };
        let Some(copy) = self.copied_name(name) else { return Ok(()) };
        let held = self.resolve_named_body(&copy.held).unwrap_or_else(|| copy.held.clone());
        if !Type::sum_type_eligible(&held.without_null().unwrap_or(held)) || self.field_in_place(copy, field, true) {
            return Ok(());
        }
        Err(Diagnostic::error(
            span,
            format!("cannot write to a nested place of a tagged-union value: `{name}[\"{field}\"]` is held at another type than `{}` gives it, so the arm reads a copy of it", copy.tested),
        )
        .with_help(format!("replace the whole field (`{name}[\"{field}\"] = ..`)")))
    }

    /// The value of a write `name[key] = value` where `name` may be read from a copy, and the type
    /// it is stored at: the real value holds that place at its member's type, not the tested one.
    pub(crate) fn value_for_copied_member(
        &mut self,
        name: &str,
        key: &TypedExpr,
        written: &Expr,
        value: TypedExpr,
        tested_slot: &Type,
        span: Span,
    ) -> Result<(TypedExpr, Type), Diagnostic> {
        let as_tested = |value| Ok((value, tested_slot.clone()));
        let Some(copy) = self.copied_name(name) else { return as_tested(value) };
        let [member] = copy.members.as_slice() else { return as_tested(value) };
        let (held, place) = match (member, key) {
            (Type::Object { fields, .. }, TypedExpr::StringLit(k, ..)) => (fields.get(k).cloned(), format!("\"{k}\"")),
            (Type::Map { value, .. }, _) => (Some((**value).clone()), "..".to_string()),
            (Type::Array(element), _) => (Some((**element).clone()), "..".to_string()),
            (Type::FixedArray(elements), TypedExpr::IntLit(i, ..)) => (elements.get(*i as usize).cloned(), i.to_string()),
            _ => (None, String::new()),
        };
        let Some(held) = held else { return as_tested(value) };
        let tested = copy.tested.clone();
        // A literal is made where it is stored, so it is made at the member's type.
        let value = match value {
            _ if matches!(written, Expr::Array(..) | Expr::Object(..)) => self.check_expr(written, &held)?,
            TypedExpr::Coerce { expr, .. } if self.types_compatible(&expr.ty(), &held) => *expr,
            value => value,
        };
        if !self.types_compatible(&value.ty(), &held) {
            // A list or record of narrower parts is stored as it is, so that it stays the same one.
            if self.every_value_is(&value.ty(), &held) {
                let ty = value.ty();
                return Ok((value, ty));
            }
            return Err(Diagnostic::error(
                span,
                format!("cannot write {} to `{name}[{place}]`: `{tested}` allows it, but the value narrowed by `is` holds {held} there", value.ty()),
            )
            .with_help(format!("write a {held}")));
        }
        Ok((value, held))
    }

    fn every_value_is(&self, value: &Type, held: &Type) -> bool {
        let mut named_defs = Vec::new();
        let mut seen = std::collections::HashSet::new();
        crate::checker::call::collect_named_defs(&self.env, value, &mut seen, &mut named_defs);
        crate::checker::call::collect_named_defs(&self.env, held, &mut seen, &mut named_defs);
        let field = |ty: &Type| indexmap::IndexMap::from([(String::new(), ty.clone())]);
        crate::exhaustiveness::takes_every_value(&field(held), &field(value), &named_defs, false)
    }

    /// Give `expr`, a guard or body checked with the narrowed name, its copy if it needs one.
    pub(crate) fn copy_narrowed(&mut self, copy: &NarrowCopy, mut expr: TypedExpr) -> TypedExpr {
        let mut written = false;
        if self.reads_in_place(copy, &mut expr, &mut written) {
            self.read_from_member(copy, &mut expr);
            return expr;
        }
        let span = expr.span();
        let rewritten = writes_through(&mut expr, copy);
        let called = calls(&mut expr);
        let slot = self.env.define("$narrowed".to_string(), copy.tested.clone(), rewritten || called);
        rename(&mut expr, copy.slot, &copy.tested, slot, rewritten);
        if called {
            let refresh = self.refresh(copy, slot, span);
            self.refresh_after_calls(&mut expr, &refresh);
        }
        if rewritten {
            let retake = self.copy_value(copy, true, span);
            take_again_after_writes(&mut expr, copy, slot, &retake);
        }
        let value = self.copy_value(copy, false, span);
        let ty = expr.ty();
        let tested = copy.tested.clone();
        let bind = if rewritten || called {
            TypedStmt::Var { slot, name: None, value, ty: tested, annotated: false, span }
        } else {
            TypedStmt::Val { slot, name: None, value, ty: tested, annotated: false, span }
        };
        TypedExpr::Block { stmts: vec![bind], expr: Box::new(expr), ty, span }
    }

    /// Take the copy in `slot` again if the value still passes the test.
    fn refresh(&self, copy: &NarrowCopy, slot: usize, span: Span) -> TypedExpr {
        let any = crate::resolve::any_val_type();
        let held = TypedExpr::LocalGet { slot: copy.slot, ty: copy.held.clone(), span };
        let boxed = TypedExpr::Coerce { expr: Box::new(held), from: copy.held.clone(), to: any, span };
        let mut named_defs = Vec::new();
        crate::checker::call::collect_named_defs(&self.env, &copy.tested, &mut std::collections::HashSet::new(), &mut named_defs);
        let test = TypedExpr::Is {
            expr: Box::new(boxed),
            pattern: TypedPattern::TypeCheckDeep(copy.tested.clone(), named_defs, span),
            span,
        };
        let value = self.copy_value(copy, false, span);
        let take = TypedExpr::LocalSet { slot, value: Box::new(value), ty: copy.tested.clone(), span };
        let then = TypedExpr::Block {
            stmts: vec![TypedStmt::Expr(take)],
            expr: Box::new(TypedExpr::NullLit(span)),
            ty: Type::Null,
            span,
        };
        TypedExpr::If {
            cond: Box::new(test),
            then_br: Box::new(then),
            else_br: Box::new(TypedExpr::NullLit(span)),
            result_type: Type::Null,
            span,
        }
    }

    /// Run `refresh` after each call in `expr` outside a nested function, so that later reads see
    /// what the call wrote.
    fn refresh_after_calls(&mut self, expr: &mut TypedExpr, refresh: &TypedExpr) {
        if matches!(expr, TypedExpr::Function { .. }) {
            return;
        }
        for_each_child_mut(expr, &mut |c| self.refresh_after_calls(c, refresh));
        if !matches!(expr, TypedExpr::Call { .. }) {
            return;
        }
        let span = expr.span();
        let ty = expr.ty();
        let slot = self.env.define("$called".to_string(), ty.clone(), false);
        let call = std::mem::replace(expr, TypedExpr::NullLit(span));
        *expr = TypedExpr::Block {
            stmts: vec![
                TypedStmt::Val { slot, name: None, value: call, ty: ty.clone(), annotated: false, span },
                TypedStmt::Expr(refresh.clone()),
            ],
            expr: Box::new(TypedExpr::LocalGet { slot, ty: ty.clone(), span }),
            ty,
            span,
        };
    }

    /// The narrowed value copied out of the union. `check` tests it again first, for a copy taken
    /// after the arm has run code that could have changed it.
    fn copy_value(&self, copy: &NarrowCopy, check: bool, span: Span) -> TypedExpr {
        let any = crate::resolve::any_val_type();
        let held = TypedExpr::LocalGet { slot: copy.slot, ty: copy.held.clone(), span };
        let boxed = TypedExpr::Coerce { expr: Box::new(held), from: copy.held.clone(), to: any.clone(), span };
        let mut named_defs = Vec::new();
        crate::checker::call::collect_named_defs(&self.env, &copy.tested, &mut std::collections::HashSet::new(), &mut named_defs);
        let retest = check.then(|| boxed.clone());
        let test_defs = named_defs.clone();
        let boxed = if check {
            TypedExpr::FromJson {
                check: true,
                tested: false,
                target: copy.tested.clone(),
                value: Box::new(boxed),
                result_type: any.clone(),
                named_defs: named_defs.clone(),
                span,
            }
        } else {
            boxed
        };
        let viewed = TypedExpr::FromJson {
            check: true,
            tested: true,
            target: copy.tested.clone(),
            value: Box::new(boxed),
            result_type: any.clone(),
            named_defs,
            span,
        };
        let copied = TypedExpr::Coerce { expr: Box::new(viewed), from: any, to: copy.tested.clone(), span };
        let Some(boxed) = retest else { return copied };
        // The `is` test is what packs a number list written since the arm was entered.
        let test = TypedExpr::Is {
            expr: Box::new(boxed),
            pattern: TypedPattern::TypeCheckDeep(copy.tested.clone(), test_defs, span),
            span,
        };
        TypedExpr::Block { stmts: vec![TypedStmt::Expr(test)], expr: Box::new(copied), ty: copy.tested.clone(), span }
    }

    /// Whether every use of the narrowed name in `expr`, taken in evaluation order, reads a field
    /// that can be taken from the value itself. `written` is set once something that could write
    /// the value has run.
    fn reads_in_place(&self, copy: &NarrowCopy, expr: &mut TypedExpr, written: &mut bool) -> bool {
        let field = match expr {
            TypedExpr::FieldGet { object, field, .. } if is_narrowed(object, copy) => Some(field.clone()),
            TypedExpr::Index { object, key, .. } if is_narrowed(object, copy) => match key.as_ref() {
                TypedExpr::StringLit(k, ..) => Some(k.clone()),
                _ => return false,
            },
            TypedExpr::LocalGet { .. } => return !is_narrowed(expr, copy),
            TypedExpr::Function { captures, .. } => return captures.iter().all(|c| c.outer_slot != copy.slot),
            _ => None,
        };
        if let Some(field) = field {
            return self.field_in_place(copy, &field, *written);
        }
        let mut ok = true;
        for_each_child_mut(expr, &mut |c| ok = ok && self.reads_in_place(copy, c, written));
        if matches!(expr, TypedExpr::Call { .. } | TypedExpr::IndexSet { .. }) {
            *written = true;
        }
        ok
    }

    /// The type the one selectable member holds `field` at, if reading it there gives what a read
    /// at the tested type would.
    fn held_field(&self, copy: &NarrowCopy, field: &str, written: bool) -> Option<(Type, Type)> {
        let resolved = |t: &Type| self.resolve_named_body(t).unwrap_or_else(|| t.clone());
        let [Type::Object { fields: held, .. }] = copy.members.as_slice() else { return None };
        let Type::Object { fields: wanted, .. } = resolved(&copy.tested) else { return None };
        let (held, want) = (held.get(field)?, wanted.get(field)?);
        let narrower = resolved(want);
        let scalar = narrower.is_numeric() || matches!(narrower, Type::Bool | Type::Str | Type::StrLit(_) | Type::IntLit(_));
        (self.same_spelled_out(held, want, &mut Vec::new()) || (scalar && !written)).then(|| (held.clone(), want.clone()))
    }

    fn field_in_place(&self, copy: &NarrowCopy, field: &str, written: bool) -> bool {
        self.held_field(copy, field, written).is_some()
    }

    /// Spell the reads of an `expr` that `reads_in_place` accepted as reads of the member, which
    /// is what the value's layout is, converting where the tested type is narrower.
    fn read_from_member(&self, copy: &NarrowCopy, expr: &mut TypedExpr) {
        let [member] = copy.members.as_slice() else { return };
        let read = match expr {
            TypedExpr::FieldGet { object, field, result_type, .. } if is_narrowed(object, copy) => Some((object, field.clone(), result_type)),
            TypedExpr::Index { object, key, result_type, .. } if is_narrowed(object, copy) => match key.as_ref() {
                TypedExpr::StringLit(k, ..) => Some((object, k.clone(), result_type)),
                _ => None,
            },
            _ => None,
        };
        let Some((object, field, result_type)) = read else {
            for_each_child_mut(expr, &mut |c| self.read_from_member(copy, c));
            return;
        };
        let Some((held, _)) = self.held_field(copy, &field, false) else { return };
        if let TypedExpr::LocalGet { ty, .. } = object.as_mut() {
            *ty = member.clone();
        }
        let want = result_type.clone();
        if held == want {
            return;
        }
        *result_type = held.clone();
        let span = expr.span();
        let inner = std::mem::replace(expr, TypedExpr::NullLit(span));
        *expr = TypedExpr::Coerce { expr: Box::new(inner), from: held, to: want, span };
    }
}

fn is_narrowed(expr: &TypedExpr, copy: &NarrowCopy) -> bool {
    matches!(expr, TypedExpr::LocalGet { slot, ty, .. } if *slot == copy.slot && *ty == copy.tested)
}

/// Whether `expr` makes a call outside a nested function.
fn calls(expr: &mut TypedExpr) -> bool {
    match expr {
        TypedExpr::Function { .. } => false,
        TypedExpr::Call { .. } => true,
        _ => {
            let mut found = false;
            for_each_child_mut(expr, &mut |c| found = found || calls(c));
            found
        }
    }
}

/// Whether `expr` writes a field of the value through the narrowed name.
fn writes_through(expr: &mut TypedExpr, copy: &NarrowCopy) -> bool {
    if is_direct_write(expr, copy) {
        return true;
    }
    let mut found = false;
    for_each_child_mut(expr, &mut |c| found = found || writes_through(c, copy));
    found
}

fn is_direct_write(expr: &TypedExpr, copy: &NarrowCopy) -> bool {
    matches!(expr, TypedExpr::IndexSet { object, .. } if matches!(object.as_ref(), TypedExpr::LocalGet { slot, ty, .. } if *slot == copy.slot && *ty != copy.tested))
}

fn take_again_after_writes(expr: &mut TypedExpr, copy: &NarrowCopy, to: usize, value: &TypedExpr) {
    for_each_child_mut(expr, &mut |c| take_again_after_writes(c, copy, to, value));
    if !is_direct_write(expr, copy) {
        return;
    }
    let span = expr.span();
    let write = std::mem::replace(expr, TypedExpr::NullLit(span));
    let take = TypedExpr::LocalSet { slot: to, value: Box::new(value.clone()), ty: copy.tested.clone(), span };
    *expr = TypedExpr::Block {
        stmts: vec![TypedStmt::Expr(write), TypedStmt::Expr(take)],
        expr: Box::new(TypedExpr::NullLit(span)),
        ty: Type::Null,
        span,
    };
}

/// Point every use of `slot` at the type `tested` to `to`. A function that also writes through
/// `slot` captures both.
fn rename(expr: &mut TypedExpr, slot: usize, tested: &Type, to: usize, rewritten: bool) {
    if let TypedExpr::LocalGet { slot: s, ty, .. } = expr {
        if *s == slot && ty == tested {
            *s = to;
        }
    }
    for_each_child_mut(expr, &mut |c| rename(c, slot, tested, to, rewritten));
    if let TypedExpr::Function { captures, body, .. } = expr {
        let Some(at) = captures.iter().position(|c| c.outer_slot == slot) else { return };
        let mut copy = captures[at].clone();
        copy.outer_slot = to;
        copy.ty = tested.clone();
        copy.is_mutable = rewritten;
        if uses(body, slot) {
            if rewritten {
                captures.push(copy);
            }
        } else {
            captures[at] = copy;
        }
    }
}

fn uses(expr: &mut TypedExpr, slot: usize) -> bool {
    if matches!(expr, TypedExpr::LocalGet { slot: s, .. } if *s == slot) {
        return true;
    }
    let mut found = false;
    for_each_child_mut(expr, &mut |c| found = found || uses(c, slot));
    found
}
