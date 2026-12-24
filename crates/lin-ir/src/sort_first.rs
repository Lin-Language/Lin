//! `xs.sortBy(k)` whose result is only read from the front (`.take(n)`, `.slice(0, n)`, `[i]`) calls
//! `std/array`'s `_sortByFirst` instead, which puts only those elements in order. The reader stays as
//! it was, so only the length of the list it reads from changes.

use std::collections::{HashMap, HashSet};

use lin_check::typed_ir::*;
use lin_check::types::Type;
use lin_common::Span;

use crate::monomorphize::ReplacedExports;

const VARIANT: &str = "_sortByFirst";

/// How many leading elements a reader needs: a constant, or an immutable binding read where the
/// reader has it.
#[derive(Clone)]
enum Count {
    Known(i64),
    Bound(TypedExpr),
}

struct Facts {
    sort_by: HashSet<usize>,
    take: HashSet<usize>,
    slice: HashSet<usize>,
    immutable: HashSet<usize>,
    constants: HashMap<usize, i64>,
    uses: HashMap<usize, usize>,
    variant: usize,
    variant_ty: Type,
    rewritten: bool,
}

pub fn rewrite(module: &mut TypedModule, imports: &std::collections::BTreeMap<String, TypedModule>, replaced: &ReplacedExports) {
    let is_replaced = |path: &str, name: &str| replaced.get(path).is_some_and(|names| names.contains(name));
    if std::env::var_os("LIN_NO_SORT_FIRST").is_some() || is_replaced("std/array", "sortBy") {
        return;
    }
    let mut sort_by = HashSet::new();
    let mut take = HashSet::new();
    let mut slice = HashSet::new();
    for statement in &module.statements {
        let TypedStmt::Import { path, bindings, .. } = statement else { continue };
        for binding in bindings {
            match (path.as_str(), binding.name.as_str()) {
                ("std/array", "sortBy") => sort_by.insert(binding.slot),
                ("std/iter", "take") if !is_replaced(path, "take") => take.insert(binding.slot),
                ("std/array", "slice") if !is_replaced(path, "slice") => slice.insert(binding.slot),
                _ => false,
            };
        }
    }
    if sort_by.is_empty() {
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
    let mut facts = Facts {
        sort_by,
        take,
        slice,
        immutable: HashSet::new(),
        constants: HashMap::new(),
        uses: HashMap::new(),
        variant: crate::monomorphize::max_slot(module) + 1,
        variant_ty,
        rewritten: false,
    };
    for statement in &mut module.statements {
        note_binding(statement, &mut facts);
        for_each_child_stmt_mut(statement, &mut |e| survey(e, &mut facts));
    }
    for statement in &mut module.statements {
        for_each_child_stmt_mut(statement, &mut |e| visit(e, &mut facts));
    }
    if facts.rewritten {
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

fn note_binding(statement: &TypedStmt, facts: &mut Facts) {
    if let TypedStmt::Val { slot, value, .. } = statement {
        facts.immutable.insert(*slot);
        if let TypedExpr::IntLit(n, ..) = value {
            facts.constants.insert(*slot, *n);
        }
    }
}

fn survey(expr: &mut TypedExpr, facts: &mut Facts) {
    match expr {
        TypedExpr::LocalGet { slot, .. } | TypedExpr::LocalSet { slot, .. } => {
            *facts.uses.entry(*slot).or_default() += 1;
        }
        TypedExpr::Function { params, .. } => facts.immutable.extend(params.iter().map(|p| p.slot)),
        TypedExpr::Block { stmts, .. } => stmts.iter().for_each(|s| note_binding(s, facts)),
        _ => {}
    }
    for_each_child_mut(expr, &mut |c| survey(c, facts));
}

fn peel(expr: &mut TypedExpr) -> &mut TypedExpr {
    match expr {
        TypedExpr::Coerce { expr, .. } => peel(expr),
        other => other,
    }
}

fn count_of(n: &TypedExpr, facts: &Facts) -> Option<Count> {
    match n {
        TypedExpr::IntLit(n, ..) => Some(Count::Known(*n)),
        TypedExpr::LocalGet { slot, ty, .. } => match facts.constants.get(slot) {
            Some(n) => Some(Count::Known(*n)),
            None if facts.immutable.contains(slot) && *ty == Type::Int32 => Some(Count::Bound(n.clone())),
            None => None,
        },
        _ => None,
    }
}

/// The list `expr` reads from the front, and how far.
fn reader<'a>(expr: &'a mut TypedExpr, facts: &Facts) -> Option<(&'a mut TypedExpr, Count)> {
    match expr {
        TypedExpr::Call { func, args, partial: false, .. } => {
            let TypedExpr::LocalGet { slot, .. } = func.as_ref() else { return None };
            let count = match args.as_slice() {
                [_, n] if facts.take.contains(slot) => count_of(n, facts)?,
                [_, TypedExpr::IntLit(0, ..), n] if facts.slice.contains(slot) => count_of(n, facts)?,
                _ => return None,
            };
            Some((peel(&mut args[0]), count))
        }
        TypedExpr::Index { object, key, .. } => match key.as_ref() {
            TypedExpr::IntLit(i, ..) if *i >= 0 => Some((peel(object), Count::Known(i.checked_add(1)?))),
            _ => None,
        },
        _ => None,
    }
}

fn is_sort_by(expr: &TypedExpr, facts: &Facts) -> bool {
    matches!(expr, TypedExpr::Call { func, args, partial: false, .. }
        if args.len() == 2 && matches!(func.as_ref(), TypedExpr::LocalGet { slot, .. } if facts.sort_by.contains(slot)))
}

/// Turn the `sortBy` call into one that orders `count` elements.
fn shorten(call: &mut TypedExpr, count: Count, facts: &mut Facts) {
    let TypedExpr::Call { func, args, span, .. } = call else { return };
    let span = *span;
    let count = match count {
        // Negative counts from the end for `slice`, so it needs the whole list.
        Count::Known(n) => TypedExpr::IntLit(i32::try_from(n).map_or(-1, i64::from), Type::Int32, span),
        Count::Bound(n) => n,
    };
    **func = TypedExpr::LocalGet { slot: facts.variant, ty: facts.variant_ty.clone(), span };
    args.push(count);
    facts.rewritten = true;
}

/// How far the readers of `slot` in `expr` go, adding each to `readers`. `None` if one of them does
/// not say a constant.
fn readers_of(expr: &mut TypedExpr, slot: usize, facts: &Facts, readers: &mut usize) -> Option<i64> {
    let mut far = 0;
    if let Some((list, count)) = reader(expr, facts) {
        if matches!(list, TypedExpr::LocalGet { slot: s, .. } if *s == slot) {
            let Count::Known(n) = count else { return None };
            if n < 0 {
                return None;
            }
            *readers += 1;
            far = n;
        }
    }
    let mut known = true;
    for_each_child_mut(expr, &mut |c| match readers_of(c, slot, facts, readers) {
        Some(n) => far = far.max(n),
        None => known = false,
    });
    known.then_some(far)
}

fn visit(expr: &mut TypedExpr, facts: &mut Facts) {
    if let Some((list, count)) = reader(expr, facts) {
        if is_sort_by(list, facts) {
            shorten(list, count, facts);
        }
    }
    if let TypedExpr::Block { stmts, expr: tail, .. } = expr {
        for i in 0..stmts.len() {
            let (bound, after) = stmts.split_at_mut(i + 1);
            let TypedStmt::Val { slot, value, .. } = &mut bound[i] else { continue };
            let slot = *slot;
            if !is_sort_by(value, facts) {
                continue;
            }
            let mut readers = 0;
            let mut far = Some(0);
            let mut read = |e: &mut TypedExpr| {
                far = far.zip(readers_of(e, slot, facts, &mut readers)).map(|(a, b): (i64, i64)| a.max(b));
            };
            after.iter_mut().for_each(|s| for_each_child_stmt_mut(s, &mut read));
            read(tail);
            // Every use of the binding reads from the front.
            if let Some(far) = far {
                if readers > 0 && facts.uses.get(&slot) == Some(&readers) {
                    shorten(value, Count::Known(far), facts);
                }
            }
        }
    }
    for_each_child_mut(expr, &mut |c| visit(c, facts));
}
