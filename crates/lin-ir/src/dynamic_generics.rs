//! Indexing, destructuring and spreading a `T` are dynamic, as on `AnyVal` (spec §5.6). A
//! specialisation whose type argument has no static form of the read does it on the boxed value,
//! and drops the branches its type tests rule out.

use std::collections::HashMap;

use lin_check::typed_ir::{for_each_child_mut, TypedExpr, TypedPattern, TypedStmt};
use lin_check::Type;
use lin_parse::ast::BinOp;

use crate::monomorphize::subst_type;

const DYNAMIC: Type = Type::TypeVar(u32::MAX);

/// What a read needs of the value it is made on.
#[derive(Clone, Copy)]
enum Read<'a> {
    Key(&'a Type),
    Fields,
    Elements,
}

/// Whether a value of type `ty` has a static form of `read`.
fn supports(ty: &Type, read: Read<'_>) -> bool {
    match ty {
        Type::TypeVar(_) | Type::Named(_) | Type::Never => true,
        Type::Object { .. } => match read {
            Read::Key(key) => is_string(key),
            Read::Fields => true,
            Read::Elements => false,
        },
        Type::Map { key: held, .. } => match read {
            Read::Key(key) => is_string(held) == is_string(key),
            Read::Fields => is_string(held),
            Read::Elements => false,
        },
        Type::Array(_) | Type::FixedArray(_) => match read {
            Read::Key(key) => !is_string(key),
            Read::Fields => false,
            Read::Elements => true,
        },
        Type::Union(members) => {
            let mut held = members.iter().filter(|m| !matches!(m, Type::Null)).peekable();
            held.peek().is_some() && held.all(|m| supports(m, read))
        }
        _ => false,
    }
}

/// Whether a value of type `ty` can be written at `key` as it stands.
fn takes(ty: &Type, key: &TypedExpr, value: &Type) -> bool {
    let fits = |slot: &Type| {
        *slot == DYNAMIC || (*value != DYNAMIC && lin_check::compat::is_compatible(value, slot))
    };
    match ty {
        Type::Array(element) => !is_string(&key.ty()) && fits(element),
        Type::FixedArray(elements) => !is_string(&key.ty()) && elements.iter().all(fits),
        Type::Map { key: held, value: slot, .. } => is_string(held) == is_string(&key.ty()) && fits(slot),
        Type::Object { fields, .. } => match key {
            TypedExpr::StringLit(name, ..) => fields.get(name).is_some_and(fits),
            _ => false,
        },
        Type::TypeVar(_) | Type::Named(_) => true,
        _ => false,
    }
}

fn is_string(ty: &Type) -> bool {
    match ty {
        Type::Str | Type::StrLit(_) => true,
        Type::Union(members) => members.iter().all(|m| matches!(m, Type::Null) || is_string(m)),
        _ => false,
    }
}

fn is_generic(ty: &Type) -> bool {
    ty.contains_type_var() && *ty != DYNAMIC
}

/// Box `value`, a read of a `T`, where its type argument cannot take `read`.
fn box_unsupported(value: &mut TypedExpr, read: Read<'_>, subs: &HashMap<u32, Type>) -> bool {
    let from = value.ty();
    if !is_generic(&from) || supports(&subst_type(&from, subs), read) {
        return false;
    }
    let span = value.span();
    let inner = std::mem::replace(value, TypedExpr::NullLit(span));
    *value = TypedExpr::Coerce { expr: Box::new(inner), from, to: DYNAMIC, span };
    true
}

/// The coarse kind of a value or of what a test accepts; `None` where it is not one kind.
fn kind(ty: &Type) -> Option<u8> {
    Some(match ty {
        _ if ty.is_numeric() => 0,
        Type::Bool => 1,
        Type::Str | Type::StrLit(_) => 2,
        Type::Null => 3,
        Type::Array(_) | Type::FixedArray(_) => 4,
        Type::Object { .. } | Type::Map { .. } => 5,
        Type::Function { .. } => 6,
        _ => return None,
    })
}

/// A test of a `T` that its type argument can never pass.
fn is_dead_test(test: &TypedExpr, subs: &HashMap<u32, Type>) -> bool {
    let TypedExpr::Is { expr, pattern, .. } = test else { return false };
    let tested = expr.ty();
    if !is_generic(&tested) {
        return false;
    }
    let wanted = match pattern {
        TypedPattern::TypeCheck(ty, _) => kind(ty),
        TypedPattern::Object { .. } => Some(5),
        TypedPattern::Array { .. } => Some(4),
        _ => None,
    };
    matches!((kind(&subst_type(&tested, subs)), wanted), (Some(a), Some(b)) if a != b)
}

/// Whether leaving `expr` unevaluated cannot be observed.
fn is_silent(expr: &TypedExpr, subs: &HashMap<u32, Type>) -> bool {
    match expr {
        TypedExpr::LocalGet { .. } | TypedExpr::BoolLit(..) | TypedExpr::NullLit(..) => true,
        TypedExpr::Coerce { expr, to, .. } => *to == DYNAMIC && is_silent(expr, subs),
        TypedExpr::Index { object, key, .. } => {
            matches!(key.as_ref(), TypedExpr::StringLit(..))
                && matches!(subst_type(&object.ty(), subs), Type::Object { .. })
                && is_silent(object, subs)
        }
        _ => false,
    }
}

/// `first`, evaluated for its effects, then `then`.
fn after(first: TypedExpr, then: TypedExpr, subs: &HashMap<u32, Type>) -> TypedExpr {
    if is_silent(&first, subs) {
        return then;
    }
    let (ty, span) = (then.ty(), first.span());
    TypedExpr::Block { stmts: vec![TypedStmt::Expr(first)], expr: Box::new(then), ty, span }
}

fn is_always_false(cond: &TypedExpr) -> bool {
    match cond {
        TypedExpr::BoolLit(value, ..) => !value,
        TypedExpr::Block { expr, .. } => is_always_false(expr),
        TypedExpr::BinaryOp { left, op: BinOp::And, right, .. } => {
            is_always_false(left) || is_always_false(right)
        }
        _ => false,
    }
}

/// Rewrite the generic body `expr` for the instantiation `subs`, before its types are substituted.
pub(crate) fn make_reads_dynamic(expr: &mut TypedExpr, subs: &HashMap<u32, Type>) {
    for_each_child_mut(expr, &mut |c| make_reads_dynamic(c, subs));
    if is_dead_test(expr, subs) {
        let span = expr.span();
        if let TypedExpr::Is { expr: tested, .. } = std::mem::replace(expr, TypedExpr::NullLit(span)) {
            *expr = after(*tested, TypedExpr::BoolLit(false, span), subs);
        }
        return;
    }
    match expr {
        TypedExpr::If { cond, else_br, result_type, span, .. } if is_always_false(cond) => {
            let (to, span) = (result_type.clone(), *span);
            let cond = std::mem::replace(cond.as_mut(), TypedExpr::NullLit(span));
            let mut kept = std::mem::replace(else_br.as_mut(), TypedExpr::NullLit(span));
            let from = kept.ty();
            if from != to {
                kept = TypedExpr::Coerce { expr: Box::new(kept), from, to, span };
            }
            *expr = after(cond, kept, subs);
        }
        TypedExpr::BinaryOp { left, op: BinOp::And, .. } if is_always_false(left) => {
            let span = left.span();
            *expr = std::mem::replace(left.as_mut(), TypedExpr::NullLit(span));
        }
        TypedExpr::Index { object, key, .. } => {
            let key = subst_type(&key.ty(), subs);
            box_unsupported(object, Read::Key(&key), subs);
        }
        TypedExpr::IndexSet { object, key, value, obj_ty, .. } => {
            let value = subst_type(&value.ty(), subs);
            let boxed = match (&object.ty(), key.as_ref()) {
                // A write into a `T` is checked as one into an `AnyVal`, and reaches the value
                // itself where `T` is a union.
                (Type::TypeVar(id), key) if *id != u32::MAX => {
                    let from = object.ty();
                    if takes(&subst_type(&from, subs), key, &value) {
                        false
                    } else {
                        let span = object.span();
                        let inner = std::mem::replace(object.as_mut(), TypedExpr::NullLit(span));
                        **object = TypedExpr::Coerce { expr: Box::new(inner), from, to: DYNAMIC, span };
                        true
                    }
                }
                _ => {
                    let key = subst_type(&key.ty(), subs);
                    box_unsupported(object, Read::Key(&key), subs)
                }
            };
            if boxed {
                *obj_ty = DYNAMIC;
            }
        }
        TypedExpr::MakeObject { spreads, .. } => {
            for spread in spreads {
                box_unsupported(spread, Read::Fields, subs);
            }
        }
        TypedExpr::MakeArray { spreads, .. } => {
            for (_, spread) in spreads {
                box_unsupported(spread, Read::Elements, subs);
            }
        }
        TypedExpr::Block { stmts, .. } => {
            for stmt in stmts {
                match stmt {
                    TypedStmt::Destructure { value, obj_ty, .. } => {
                        if box_unsupported(value, Read::Fields, subs) {
                            *obj_ty = DYNAMIC;
                        }
                    }
                    TypedStmt::ArrayDestructure { value, .. } => {
                        box_unsupported(value, Read::Elements, subs);
                    }
                    _ => {}
                }
            }
        }
        _ => {}
    }
}
