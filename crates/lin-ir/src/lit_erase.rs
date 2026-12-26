//! Integer-literal unions held as plain integers (PERFORMANCE.md § Literal-union erasure).
//!
//! A union made only of integer literals (`type DayOfWeek = 0 | 1 | 2 | 3 | 4 | 5 | 6`) has one
//! runtime value per member and each member is an `Int32`. Its checked, boxed `TaggedVal*` form
//! buys nothing, so after type checking every such union is replaced by `Int32` in the typed IR
//! the lowerer sees: values are unboxed register integers, equality and `match` are integer
//! compares, and a record field, array element or call crossing carries the integer directly.
//! Widening to `AnyVal`, a mixed union, `String` conversion and JSON are the ordinary `Int32`
//! crossings.
//!
//! The erasure is a representation choice, not a language change: it runs strictly after the type
//! checker, so membership is still enforced for every source-level assignment. The positions that
//! validate against the declared type at run time keep it: the `fromJson` target, `is`/`has`
//! pattern types and their named definitions.

use lin_check::typed_ir::*;
use lin_check::types::Type;

use std::collections::HashMap;

use crate::monomorphize::{collect_subs, for_each_child_mut, mentions_generic_tv, subst_type};
use lin_common::Span;

/// What the generic calls in `e` pass, read while the literal types are still there: a specialisation
/// tests and converts to them although its values are held erased. A call through an annotated alias
/// of a generic has its types on the callee.
fn record_call_types(e: &mut TypedExpr, out: &mut HashMap<Span, Vec<Type>>) {
    if let TypedExpr::Call { func, args, span, .. } = e {
        if let Type::Function { params, .. } = func.ty() {
            let generic = params.iter().any(mentions_generic_tv);
            let types: Vec<Type> = if generic { args.iter().map(TypedExpr::ty).collect() } else { params.clone() };
            record_types(*span, types, out);
            let mut subs = HashMap::new();
            if generic {
                for (param, arg) in params.iter().zip(args.iter()) {
                    if !matches!(arg.ty(), Type::Function { .. }) {
                        collect_subs(param, &arg.ty(), &mut subs);
                    }
                }
            }
            for (param, arg) in params.iter().zip(args.iter_mut()) {
                record_value_types(arg, &subst_type(param, &subs), out);
            }
        }
    }
    if let TypedExpr::Block { stmts, .. } = e {
        for s in stmts.iter_mut() {
            if let TypedStmt::Val { value, ty, .. } | TypedStmt::Var { value, ty, .. } = s {
                record_value_types(value, ty, out);
            }
        }
    }
    for_each_child_mut(e, &mut |c| record_call_types(c, out));
}

fn record_types(span: Span, types: Vec<Type>, out: &mut HashMap<Span, Vec<Type>>) {
    if types.iter().any(|t| mentions_generic_tv(t) || erase_type(t) != *t) {
        out.insert(span, types);
    }
}

/// A generic function used as a value of type `expected` is later wrapped in a call of it, at the
/// reference's span.
fn record_value_types(e: &mut TypedExpr, expected: &Type, out: &mut HashMap<Span, Vec<Type>>) {
    match e {
        TypedExpr::LocalGet { ty, span, .. } if mentions_generic_tv(ty) => {
            if let (Type::Function { .. }, Type::Function { params, .. }) = (&*ty, expected) {
                record_types(*span, params.clone(), out);
            }
        }
        TypedExpr::If { then_br, else_br, .. } => {
            record_value_types(then_br, expected, out);
            record_value_types(else_br, expected, out);
        }
        TypedExpr::Block { expr, .. } => record_value_types(expr, expected, out),
        TypedExpr::MakeArray { elements, .. } => {
            if let Type::Array(element) = expected {
                for x in elements.iter_mut() {
                    record_value_types(x, element, out);
                }
            }
        }
        _ => {}
    }
}

fn fits_i32(n: i64) -> bool {
    n >= i32::MIN as i64 && n <= i32::MAX as i64
}

/// Whether the narrow (`Int32`-sized) literal-union erasure is on. Literal types with a member outside
/// `Int32` are always held as `Int64`, because they have no boxed form that keeps the member.
fn narrow_erasure_enabled() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("LIN_NO_LIT_ERASE").is_none())
}

/// True for a union whose every member is a string literal.
pub fn is_str_lit_enum(ty: &Type) -> bool {
    match ty {
        Type::Union(ms) if !ms.is_empty() => ms.iter().all(|m| matches!(m, Type::StrLit(_))),
        _ => false,
    }
}

/// `ty` with every integer-literal type or union of them replaced by its integer type (`Int32`, or
/// `Int64` when a member does not fit) and every string-literal union by `String`, at any depth.
/// Integer literals inside a mixed union or another type stay, unless one needs `Int64`.
pub fn erase_type(ty: &Type) -> Type {
    if let Some(base) = ty.int_lit_storage() {
        if base == Type::Int64 || (!matches!(ty, Type::IntLit(_)) && narrow_erasure_enabled()) {
            return base;
        }
    }
    if is_str_lit_enum(ty) && std::env::var_os("LIN_ERASE_STR_OFF").is_none() {
        return Type::Str;
    }
    match ty {
        Type::Array(t) => Type::Array(Box::new(erase_type(t))),
        Type::FixedArray(ts) => Type::FixedArray(ts.iter().map(erase_type).collect()),
        Type::Object { fields, sealed, name } => Type::Object {
            fields: fields.iter().map(|(k, v)| (k.clone(), erase_type(v).record_unions_by_name())).collect(),
            sealed: *sealed,
            name: name.clone(),
        },
        // The key stays: a closed non-negative integer-literal key selects the dense map layout.
        Type::Map { key, value, name } => Type::Map {
            key: key.clone(),
            value: Box::new(erase_type(value)),
            name: name.clone(),
        },
        Type::Union(ms) => {
            let mut out: Vec<Type> = Vec::with_capacity(ms.len());
            let has_wide = ms.iter().any(|m| matches!(m, Type::IntLit(n) if !fits_i32(*n)));
            for m in ms {
                let e = match m {
                    Type::IntLit(_) if has_wide => Type::Int64,
                    Type::IntLit(_) => m.clone(),
                    _ => erase_type(m),
                };
                if !out.contains(&e) {
                    out.push(e);
                }
            }
            // Records that differ only in literal types are one record once erased, not a union of one.
            if out.len() == 1 {
                out.remove(0)
            } else {
                Type::Union(out)
            }
        }
        Type::Function { params, ret, required, lset, opaque } => Type::Function {
            params: params.iter().map(erase_type).collect(),
            ret: Box::new(erase_type(ret)),
            required: *required,
            lset: lset.clone(),
            opaque: *opaque,
        },
        Type::Iterator(t) => Type::Iterator(Box::new(erase_type(t))),
        Type::Shared(t) => Type::Shared(Box::new(erase_type(t))),
        Type::Stream(t) => Type::Stream(Box::new(erase_type(t))),
        Type::Promise(t) => Type::Promise(Box::new(erase_type(t))),
        Type::Opaque(n, ts) => Type::Opaque(n.clone(), ts.iter().map(erase_type).collect()),
        _ => ty.clone(),
    }
}

/// The type of an expression or binding. A bare integer-literal type there is held as an `Int32`, so it
/// widens into an `Int64` slot like any other `Int32`; inside a record, array or union it keeps the
/// literal, which the run-time field checks read.
fn set(ty: &mut Type) {
    *ty = match ty {
        Type::IntLit(_) => ty.int_lit_storage().unwrap_or(Type::Int32),
        _ => erase_type(ty),
    };
}

fn pattern(p: &mut TypedPattern) {
    match p {
        TypedPattern::TypeCheck(..) | TypedPattern::TypeCheckDeep(..) | TypedPattern::Wildcard(_) => {}
        TypedPattern::Literal(e) => expr(e),
        TypedPattern::Object { fields, .. } => {
            for f in fields.iter_mut() {
                set(&mut f.ty);
                if let Some(v) = f.value_pattern.as_mut() {
                    expr(v);
                }
                if let Some(t) = f.type_test.as_mut() {
                    pattern(t);
                }
            }
        }
        TypedPattern::Array { elements, rest_ty, .. } => {
            set(rest_ty);
            for e in elements.iter_mut() {
                pattern(e);
            }
        }
        TypedPattern::Binding(_, ty, _) => set(ty),
    }
}

/// A test that accepts everything its member can hold is decided by the tag, which needs the
/// pattern spelled the way the erased scrutinee is.
fn pattern_over(scrutinee: &Type, p: &mut TypedPattern) {
    if let TypedPattern::TypeCheckDeep(target, named_defs, _) = p {
        if lin_check::exhaustiveness::member_takes_every_value(scrutinee, target, named_defs) {
            *target = erase_type(target);
            for (_, body) in named_defs.iter_mut() {
                *body = erase_type(body);
            }
        }
    }
    pattern(p);
}

fn stmt_types(s: &mut TypedStmt) {
    match s {
        TypedStmt::Val { ty, .. } | TypedStmt::Var { ty, .. } => set(ty),
        TypedStmt::Destructure { obj_ty, fields, .. } => {
            set(obj_ty);
            for (_, _, t) in fields.iter_mut() {
                set(t);
            }
        }
        TypedStmt::ArrayDestructure { elem_ty, elements, rest, .. } => {
            set(elem_ty);
            for (_, _, t) in elements.iter_mut() {
                set(t);
            }
            if let Some((_, t)) = rest {
                set(t);
            }
        }
        TypedStmt::Import { bindings, .. } => {
            for b in bindings.iter_mut() {
                set(&mut b.ty);
            }
        }
        TypedStmt::ForeignImport { .. } | TypedStmt::Expr(_) => {}
    }
}

/// A read out of a union-typed receiver (`node["kind"]` over a sum, a field present in every
/// variant) gets its union result from the variants, not from one declared slot, so codegen hands
/// back the boxed union. It keeps that type and is converted explicitly. A record or list read that way is
/// the value itself under either spelling, so it takes the erased type with no conversion.
fn union_receiver_read(e: &TypedExpr) -> bool {
    fn scalar(ty: &Type) -> bool {
        match ty {
            Type::Union(members) => members.iter().all(scalar),
            Type::Object { .. } | Type::Array(_) | Type::FixedArray(_) | Type::Map { .. } | Type::Named(_) => false,
            _ => true,
        }
    }
    match e {
        TypedExpr::Index { object, result_type, .. } | TypedExpr::FieldGet { object, result_type, .. } => {
            matches!(object.ty(), Type::Union(_)) && scalar(result_type) && erase_type(result_type) != *result_type
        }
        _ => false,
    }
}

fn expr(e: &mut TypedExpr) {
    if union_receiver_read(e) {
        let span = e.span();
        let from = e.ty();
        let to = erase_type(&from);
        for_each_child_mut(e, &mut |c| expr(c));
        let inner = std::mem::replace(e, TypedExpr::NullLit(span));
        *e = TypedExpr::Coerce { expr: Box::new(inner), from, to, span };
        return;
    }
    // A dynamic value crossing into a string-literal union is checked against the literals before the
    // union becomes a plain `String`, so the check keeps the union type and the conversion to the
    // erased type follows it.
    if matches!(e, TypedExpr::Coerce { from, to, .. } if from.is_any_val() && is_str_lit_enum(to)) {
        let span = e.span();
        for_each_child_mut(e, &mut |c| expr(c));
        let TypedExpr::Coerce { expr: inner, from, to, .. } = std::mem::replace(e, TypedExpr::NullLit(span)) else {
            unreachable!()
        };
        let erased = erase_type(&to);
        let checked = TypedExpr::Coerce { expr: inner, from, to: to.clone(), span };
        *e = TypedExpr::Coerce { expr: Box::new(checked), from: to, to: erased, span };
        return;
    }
    match e {
        TypedExpr::IntLit(_, ty, _) | TypedExpr::FloatLit(_, ty, _) | TypedExpr::StringLit(_, ty, _) => set(ty),
        TypedExpr::BoolLit(..) | TypedExpr::NullLit(_) | TypedExpr::Fault { .. } | TypedExpr::StringInterp { .. } => {}
        TypedExpr::LocalGet { ty, .. } | TypedExpr::LocalSet { ty, .. } | TypedExpr::Block { ty, .. } => set(ty),
        TypedExpr::BinaryOp { result_type, .. }
        | TypedExpr::UnaryOp { result_type, .. }
        | TypedExpr::Call { result_type, .. }
        | TypedExpr::If { result_type, .. }
        | TypedExpr::Index { result_type, .. }
        | TypedExpr::FieldGet { result_type, .. } => set(result_type),
        TypedExpr::Coerce { from, to, .. } | TypedExpr::Retag { from, to, .. } => {
            set(from);
            set(to);
        }
        TypedExpr::FromJson { result_type, .. } => set(result_type),
        TypedExpr::Match { scrutinee, result_type, arms, .. } => {
            set(result_type);
            let scrutinee = scrutinee.ty();
            for arm in arms.iter_mut() {
                match &mut arm.pattern {
                    TypedMatchPattern::Is(p) => pattern_over(&scrutinee, p),
                    TypedMatchPattern::Has(p) => pattern(p),
                    TypedMatchPattern::Else => {}
                }
            }
        }
        TypedExpr::Function { params, ret_type, captures, .. } => {
            for p in params.iter_mut() {
                set(&mut p.ty);
            }
            set(ret_type);
            for c in captures.iter_mut() {
                set(&mut c.ty);
            }
        }
        TypedExpr::MakeObject { ty, .. } | TypedExpr::MakeArray { ty, .. } => set(ty),
        TypedExpr::IndexSet { obj_ty, .. } => set(obj_ty),
        TypedExpr::Is { expr, pattern: p, .. } => pattern_over(&expr.ty(), p),
        TypedExpr::Return { .. } => {}
    }
    if let TypedExpr::Block { stmts, .. } = e {
        for s in stmts.iter_mut() {
            stmt_types(s);
        }
    }
    for_each_child_mut(e, &mut |c| expr(c));
}

/// Replace every integer-literal union in `module`'s code by `Int32`. Run after type checking and
/// before monomorphization and lowering, on the entry module and every import alike, so that both
/// sides of a cross-module call agree on the representation.
pub fn erase_int_lit_unions(module: &mut TypedModule) {
    lin_check::compat::map_record_bounds(|t| erase_type(t).record_unions_by_name());
    for s in module.statements.iter_mut() {
        match s {
            TypedStmt::Val { value, ty, .. } | TypedStmt::Var { value, ty, .. } => {
                record_value_types(value, ty, &mut module.literal_call_types);
                record_call_types(value, &mut module.literal_call_types);
            }
            TypedStmt::Destructure { value, .. } | TypedStmt::ArrayDestructure { value, .. } => {
                record_call_types(value, &mut module.literal_call_types)
            }
            TypedStmt::Expr(e) => record_call_types(e, &mut module.literal_call_types),
            _ => {}
        }
        stmt_types(s);
        match s {
            TypedStmt::Val { value, .. } | TypedStmt::Var { value, .. } => expr(value),
            TypedStmt::Destructure { value, .. } | TypedStmt::ArrayDestructure { value, .. } => expr(value),
            TypedStmt::Expr(e) => expr(e),
            _ => {}
        }
    }
    for r in module.replacements.iter_mut() {
        set(&mut r.ty);
        expr(&mut r.value);
    }
}
