//! `std/string`'s `toString` of a number, boolean or string compiles to what `"${x}"` compiles to.
//!
//! `toString` takes `AnyVal`, so calling it boxes its argument. Where the argument's type is known, a
//! call becomes the interpolation itself, and `toString` passed as a callback becomes `x => "${x}"`.
//! A string is its own text.

use lin_check::typed_ir::{
    for_each_child_mut, for_each_child_stmt_mut, TypedExpr, TypedModule, TypedParam, TypedStmt, TypedStringPart,
};
use lin_check::types::Type;
use std::collections::HashSet;

struct Pass {
    /// Slots bound to `toString`.
    to_string: HashSet<usize>,
    /// Slots bound to `map`, whose callback takes the elements of its first argument.
    map: HashSet<usize>,
    next_slot: usize,
}

pub(crate) fn run(module: &mut TypedModule, replaced: &crate::monomorphize::ReplacedExports) {
    let slots = |modules: &[&str], name: &str| -> HashSet<usize> {
        if modules.iter().any(|m| replaced.get(*m).is_some_and(|names| names.iter().any(|n| n == name))) {
            return HashSet::new();
        }
        module
            .statements
            .iter()
            .filter_map(|s| match s {
                TypedStmt::Import { path, bindings, .. } if modules.contains(&path.as_str()) => Some(bindings),
                _ => None,
            })
            .flatten()
            .filter(|b| b.name == name)
            .map(|b| b.slot)
            .collect()
    };
    let to_string = slots(&["std/string"], "toString");
    if to_string.is_empty() {
        return;
    }
    let mut map = slots(&["std/iter", "std/array"], "map");
    // The monomorphizer calls the intrinsic directly where it has inlined the `map` wrapper.
    map.extend(module.intrinsics.iter().filter(|(_, name)| *name == "lin_map").map(|(slot, _)| *slot));
    let mut pass = Pass { to_string, map, next_slot: crate::monomorphize::max_slot(module) + 1 };
    for stmt in &mut module.statements {
        for_each_child_stmt_mut(stmt, &mut |e| pass.walk(e));
    }
}

fn has_own_text(ty: &Type) -> bool {
    matches!(
        ty,
        Type::Int8
            | Type::Int16
            | Type::Int32
            | Type::Int64
            | Type::UInt8
            | Type::UInt16
            | Type::UInt32
            | Type::UInt64
            | Type::Float32
            | Type::Float64
            | Type::Bool
            | Type::Str
            | Type::StrLit(_)
    )
}

/// What `toString(value)` evaluates to, for a `value` of a type that `has_own_text`.
fn text_of(value: TypedExpr) -> TypedExpr {
    match value.ty() {
        Type::Str | Type::StrLit(_) => value,
        _ => {
            let span = value.span();
            TypedExpr::StringInterp { parts: vec![TypedStringPart::Expr(value)], span }
        }
    }
}

impl Pass {
    fn walk(&mut self, expr: &mut TypedExpr) {
        for_each_child_mut(expr, &mut |e| self.walk(e));
        let TypedExpr::Call { func, args, partial: false, .. } = expr else { return };
        let TypedExpr::LocalGet { slot, .. } = func.as_ref() else { return };
        if self.to_string.contains(slot) {
            if let [value] = args.as_mut_slice() {
                let value = match value {
                    TypedExpr::Coerce { expr, .. } => expr.as_mut(),
                    value => value,
                };
                if has_own_text(&value.ty()) {
                    let value = std::mem::replace(value, TypedExpr::NullLit(lin_common::Span::dummy()));
                    *expr = text_of(value);
                }
            }
            return;
        }
        let element = match args.first().map(TypedExpr::ty) {
            Some(Type::Array(e) | Type::Iterator(e)) if self.map.contains(slot) => Some(*e),
            _ => None,
        };
        let Type::Function { params, .. } = func.ty() else { return };
        for (i, (arg, param)) in args.iter_mut().zip(params).enumerate() {
            let Type::Function { params: inner, .. } = param else { continue };
            let value_ty = match (&element, inner.first()) {
                (Some(element), _) if i == 1 => element,
                (_, Some(first)) => first,
                _ => continue,
            };
            if has_own_text(value_ty) && self.is_to_string(arg) {
                *arg = self.lambda(value_ty.clone(), arg.span());
            }
        }
    }

    /// Whether `expr` is `toString` as a value: the function itself, or `x => toString(x)` with `x` of
    /// any type, whose own call has not been rewritten.
    fn is_to_string(&self, expr: &TypedExpr) -> bool {
        match expr {
            TypedExpr::LocalGet { slot, .. } => return self.to_string.contains(slot),
            TypedExpr::Coerce { expr, .. } => return self.is_to_string(expr),
            _ => {}
        }
        let TypedExpr::Function { params, body, .. } = expr else { return false };
        let ([param], TypedExpr::Call { func, args, partial: false, .. }) = (params.as_slice(), body.as_ref()) else {
            return false;
        };
        let value = match args.as_slice() {
            [TypedExpr::Coerce { expr, .. }] => expr.as_ref(),
            [value] => value,
            _ => return false,
        };
        matches!(param.ty, Type::TypeVar(u32::MAX))
            && matches!(func.as_ref(), TypedExpr::LocalGet { slot, .. } if self.to_string.contains(slot))
            && matches!(value, TypedExpr::LocalGet { slot, .. } if *slot == param.slot)
    }

    /// `x => "${x}"` for a parameter of type `ty`.
    fn lambda(&mut self, ty: Type, span: lin_common::Span) -> TypedExpr {
        let slot = self.next_slot;
        self.next_slot += 1;
        TypedExpr::Function {
            name: None,
            params: vec![TypedParam { slot, name: "x".into(), ty: ty.clone(), default: None }],
            body: Box::new(text_of(TypedExpr::LocalGet { slot, ty, span })),
            ret_type: Type::Str,
            captures: Vec::new(),
            span,
            lambda_id: 0,
        }
    }
}
