//! A union member that a `match` arm narrows to a type with narrower parts (issue #1238).
//!
//! The value keeps the member's layout and may be written at the member's types, so the arm reads a
//! copy made at the tested type when it is entered. The runtime shares instead where the value was
//! declared with exactly that type, and marks a copy read-only. No copy is made where the arm only
//! reads fields that are safe to read from the value itself.

use super::Checker;
use crate::typed_ir::{for_each_child_mut, TypedExpr, TypedStmt};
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

    /// Refuse a write to `object[..]` that could only reach a copy. A value of a sum is always
    /// copied, its members' layouts being its own; any other union may be shared at run time.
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
        let Expr::Ident(name, _) = root else { return Ok(()) };
        let Some(copy) = self.copied_name(name) else { return Ok(()) };
        let held = self.resolve_named_body(&copy.held).unwrap_or_else(|| copy.held.clone());
        if !Type::sum_type_eligible(&held.without_null().unwrap_or(held)) || field.is_some_and(|f| self.field_in_place(copy, f, true)) {
            return Ok(());
        }
        Err(Diagnostic::error(
            span,
            format!("this writes to a copy: `{name}` is narrowed to `{}`, which the value does not hold exactly, so the arm reads a copy and the write would not reach the value", copy.tested),
        )
        .with_help(format!("test the member's own type and write through that, or make your own copy first (`val c = {{ ...{name} }}`)")))
    }

    /// Give `expr`, a guard or body checked with the narrowed name, its copy if it needs one.
    pub(crate) fn copy_narrowed(&mut self, copy: &NarrowCopy, mut expr: TypedExpr) -> TypedExpr {
        let mut written = false;
        if self.reads_in_place(copy, &mut expr, &mut written) {
            self.read_from_member(copy, &mut expr);
            return expr;
        }
        let span = expr.span();
        let slot = self.env.define("$narrowed".to_string(), copy.tested.clone(), false);
        rename(&mut expr, copy.slot, &copy.tested, slot);
        let value = self.copy_value(copy, span);
        let ty = expr.ty();
        TypedExpr::Block {
            stmts: vec![TypedStmt::Val { slot, name: None, value, ty: copy.tested.clone(), annotated: false, span }],
            expr: Box::new(expr),
            ty,
            span,
        }
    }

    fn copy_value(&self, copy: &NarrowCopy, span: Span) -> TypedExpr {
        let any = crate::resolve::any_val_type();
        let held = TypedExpr::LocalGet { slot: copy.slot, ty: copy.held.clone(), span };
        let boxed = TypedExpr::Coerce { expr: Box::new(held), from: copy.held.clone(), to: any.clone(), span };
        let mut named_defs = Vec::new();
        crate::checker::call::collect_named_defs(&self.env, &copy.tested, &mut std::collections::HashSet::new(), &mut named_defs);
        let viewed = TypedExpr::FromJson {
            check: true,
            tested: true,
            target: copy.tested.clone(),
            value: Box::new(boxed),
            result_type: any.clone(),
            named_defs,
            span,
        };
        TypedExpr::Coerce { expr: Box::new(viewed), from: any, to: copy.tested.clone(), span }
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

/// Point every use of `slot` at the type `tested` to `to`.
fn rename(expr: &mut TypedExpr, slot: usize, tested: &Type, to: usize) {
    match expr {
        TypedExpr::LocalGet { slot: s, ty, .. } if *s == slot && ty == tested => *s = to,
        TypedExpr::Function { captures, .. } => {
            for c in captures.iter_mut().filter(|c| c.outer_slot == slot) {
                c.outer_slot = to;
                c.is_mutable = false;
                c.ty = tested.clone();
            }
        }
        _ => {}
    }
    for_each_child_mut(expr, &mut |c| rename(c, slot, tested, to));
}
