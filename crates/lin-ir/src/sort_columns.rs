//! `xs.sortBy(x => [a, b])` calls `std/array`'s `_sortByColumns`: each part of the key list is kept
//! in its own list of that part's type, and the positions are ordered column by column, so no list is
//! built per element and no comparison walks two boxed lists. `_sortByFirst` is rewritten alike.

use std::collections::{BTreeMap, HashSet};

use lin_check::typed_ir::*;
use lin_check::types::Type;
use lin_common::Span;

use crate::monomorphize::ReplacedExports;

const VARIANT: &str = "_sortByColumns";

struct Facts {
    sort_by: HashSet<usize>,
    sort_by_first: HashSet<usize>,
    variant: usize,
    variant_ty: Type,
    push: usize,
    next_slot: usize,
    rewritten: bool,
}

pub fn rewrite(module: &mut TypedModule, imports: &BTreeMap<String, TypedModule>, replaced: &ReplacedExports) {
    if replaced.get("std/array").is_some_and(|names| names.contains("sortBy")) {
        return;
    }
    let mut sort_by = HashSet::new();
    let mut sort_by_first = HashSet::new();
    for statement in &module.statements {
        let TypedStmt::Import { path, bindings, .. } = statement else { continue };
        if path != "std/array" {
            continue;
        }
        for binding in bindings {
            match binding.name.as_str() {
                "sortBy" => sort_by.insert(binding.slot),
                "_sortByFirst" => sort_by_first.insert(binding.slot),
                _ => false,
            };
        }
    }
    if sort_by.is_empty() && sort_by_first.is_empty() {
        return;
    }
    let Some(variant_ty) = imports.get("std/array").and_then(|array| {
        array.statements.iter().find_map(|s| match s {
            TypedStmt::Val { name: Some(name), value, .. } if name == VARIANT => Some(value.ty()),
            _ => None,
        })
    }) else {
        return;
    };
    let base = crate::monomorphize::max_slot(module) + 1;
    let mut facts = Facts {
        sort_by,
        sort_by_first,
        variant: base,
        variant_ty,
        push: base + 1,
        next_slot: base + 2,
        rewritten: false,
    };
    for statement in &mut module.statements {
        for_each_child_stmt_mut(statement, &mut |e| visit(e, &mut facts));
    }
    if facts.rewritten {
        module.intrinsics.insert(facts.push, "lin_push".to_string());
        let binding = ImportSlot {
            name: VARIANT.to_string(),
            slot: facts.variant,
            ty: facts.variant_ty,
            symbol: None,
            is_value: false,
            alias: Vec::new(),
        };
        let import = TypedStmt::Import { path: "std/array".to_string(), bindings: vec![binding], span: Span::dummy() };
        module.statements.insert(0, import);
    }
}

fn visit(expr: &mut TypedExpr, facts: &mut Facts) {
    for_each_child_mut(expr, &mut |c| visit(c, facts));
    if let Some(columns) = columns_of(expr, facts) {
        split(expr, columns, facts);
    }
}

/// A value the runtime orders the same way held in a list of its own type as inside the key list.
fn is_column_type(ty: &Type) -> bool {
    match ty {
        Type::Union(members) => members.iter().all(|m| *m == Type::Null || is_column_type(m)),
        _ => matches!(
            ty,
            Type::Bool
                | Type::Int8
                | Type::Int16
                | Type::Int32
                | Type::Int64
                | Type::UInt8
                | Type::UInt16
                | Type::UInt32
                | Type::UInt64
                | Type::Float32
                | Type::Float64
                | Type::Str
        ),
    }
}

/// The type the key list holds its `index`th part as, if that part can be a column.
fn column_type(list: &Type, index: usize, part: &Type) -> Option<Type> {
    let held = match list {
        Type::Array(element) => element.as_ref(),
        Type::FixedArray(positions) => positions.get(index)?,
        _ => return None,
    };
    let column = match held {
        // Each part keeps the type it has.
        _ if held.is_any_val() => part,
        // Boxed as it is into a union's list, so a column of its own type orders the same.
        Type::Union(members) if members.contains(part) => part,
        Type::Union(_) => return None,
        // Converted on the way into the list, so converted on the way into the column.
        _ if held == part || (held.is_numeric() && part.is_numeric()) => held,
        _ => return None,
    };
    is_column_type(column).then(|| column.clone())
}

/// A part without the boxing into its list's union.
fn unboxed(part: &TypedExpr) -> &TypedExpr {
    match part {
        TypedExpr::Coerce { expr, from, to: Type::Union(members), .. } if members.contains(from) => expr,
        other => other,
    }
}

/// The key list at the end of a key function's body.
fn key_list(body: &mut TypedExpr) -> Option<&mut TypedExpr> {
    match body {
        TypedExpr::Block { expr, .. } => key_list(expr),
        TypedExpr::Coerce { expr, .. } => key_list(expr),
        TypedExpr::MakeArray { .. } => Some(body),
        _ => None,
    }
}

fn returns(expr: &mut TypedExpr) -> bool {
    let mut found = matches!(expr, TypedExpr::Return { .. });
    for_each_child_mut(expr, &mut |c| found |= returns(c));
    found
}

/// The column types of a `sortBy` call whose key function ends in a list literal.
fn columns_of(expr: &mut TypedExpr, facts: &Facts) -> Option<Vec<Type>> {
    let TypedExpr::Call { func, args, partial: false, .. } = expr else { return None };
    let TypedExpr::LocalGet { slot, .. } = func.as_ref() else { return None };
    let expected = if facts.sort_by.contains(slot) {
        2
    } else if facts.sort_by_first.contains(slot) {
        3
    } else {
        return None;
    };
    if args.len() != expected {
        return None;
    }
    let TypedExpr::Function { params, body, .. } = &mut args[1] else { return None };
    if params.len() != 1 || params[0].default.is_some() || returns(body) {
        return None;
    }
    let TypedExpr::MakeArray { elements, spreads, ty, .. } = key_list(body)? else { return None };
    if elements.is_empty() || !spreads.is_empty() {
        return None;
    }
    elements.iter().enumerate().map(|(i, e)| column_type(ty, i, &unboxed(e).ty())).collect()
}

/// Replace the key list by one push per column, and call the column sort.
fn split(call: &mut TypedExpr, columns: Vec<Type>, facts: &mut Facts) {
    let TypedExpr::Call { func, args, result_type, span, .. } = call else { return };
    let span = *span;
    let mut fresh = || {
        facts.next_slot += 1;
        facts.next_slot - 1
    };
    let lists: Vec<(usize, Type)> = columns.iter().map(|ty| (fresh(), Type::Array(Box::new(ty.clone())))).collect();
    let parts: Vec<usize> = columns.iter().map(|_| fresh()).collect();

    let count = if args.len() == 3 { args.pop().unwrap() } else { TypedExpr::IntLit(-1, Type::Int32, span) };
    let TypedExpr::Function { body, ret_type, captures, .. } = &mut args[1] else { return };
    let mut statements = Vec::new();
    let tail = take_tail(body, &mut statements);
    let TypedExpr::MakeArray { elements, .. } = tail else { return };
    for ((element, ty), slot) in elements.into_iter().zip(&columns).zip(&parts) {
        let element = unboxed(&element).clone();
        let from = element.ty();
        let value = if from == *ty {
            element
        } else {
            TypedExpr::Coerce { expr: Box::new(element), from, to: ty.clone(), span }
        };
        statements.push(TypedStmt::Val { slot: *slot, name: None, value, ty: ty.clone(), annotated: false, span });
    }
    for ((list, list_ty), (part, ty)) in lists.iter().zip(parts.iter().zip(&columns)) {
        captures.push(Capture { name: String::new(), outer_slot: *list, is_mutable: false, ty: list_ty.clone() });
        let push_ty = Type::func(vec![list_ty.clone(), ty.clone()], Type::Null);
        statements.push(TypedStmt::Expr(TypedExpr::Call {
            func: Box::new(TypedExpr::LocalGet { slot: facts.push, ty: push_ty, span }),
            args: vec![
                TypedExpr::LocalGet { slot: *list, ty: list_ty.clone(), span },
                TypedExpr::LocalGet { slot: *part, ty: ty.clone(), span },
            ],
            result_type: Type::Null,
            is_tail: false,
            partial: false,
            span,
        }));
    }
    **body = TypedExpr::Block { stmts: statements, expr: Box::new(TypedExpr::NullLit(span)), ty: Type::Null, span };
    *ret_type = Type::Null;

    let held = lists
        .iter()
        .map(|(slot, ty)| TypedExpr::LocalGet { slot: *slot, ty: ty.clone(), span })
        .collect();
    args.push(TypedExpr::MakeArray {
        elements: held,
        spreads: Vec::new(),
        ty: Type::Array(Box::new(Type::TypeVar(u32::MAX))),
        span,
    });
    args.push(count);
    **func = TypedExpr::LocalGet { slot: facts.variant, ty: facts.variant_ty.clone(), span };
    facts.rewritten = true;

    let result_type = result_type.clone();
    let inner = std::mem::replace(call, TypedExpr::NullLit(span));
    let stmts = lists
        .into_iter()
        .map(|(slot, ty)| {
            let value = TypedExpr::MakeArray { elements: Vec::new(), spreads: Vec::new(), ty: ty.clone(), span };
            TypedStmt::Val { slot, name: None, value, ty, annotated: true, span }
        })
        .collect();
    *call = TypedExpr::Block { stmts, expr: Box::new(inner), ty: result_type, span };
}

/// The key list at the end of `body`, moving the statements before it into `statements`.
fn take_tail(body: &mut TypedExpr, statements: &mut Vec<TypedStmt>) -> TypedExpr {
    match std::mem::replace(body, TypedExpr::NullLit(Span::dummy())) {
        TypedExpr::Block { stmts, mut expr, .. } => {
            statements.extend(stmts);
            take_tail(&mut expr, statements)
        }
        TypedExpr::Coerce { mut expr, .. } => take_tail(&mut expr, statements),
        other => other,
    }
}
