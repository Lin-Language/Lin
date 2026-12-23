//! Reads and writes through a name narrowed from `AnyVal` (issues #1067, #1069).
//!
//! `is T` accepts storage that typed code for `T` cannot read: a parsed object is a record where
//! `T` says `{ String: V }`, and a number list another thread can read stays tagged where `T` says
//! it is packed. So where `T` holds a map or a number list, an access through the narrowed name is
//! lowered as the same access on the `AnyVal` it names, which dispatches on the storage at each
//! level. A map or number list leaving such a chain as a typed value goes through `lin_view_as`
//! (`Intrinsic::FromJson { view: true, from_file: false }`), which keeps storage that already fits.

use lin_check::typed_ir::{TypedExpr, TypedPattern, TypedStmt, TypedStringPart};

use super::*;

/// Whether `ty` is a dynamic type, whose values carry their own storage.
fn is_dynamic(ty: &Type) -> bool {
    ty.is_any_val() || matches!(ty, Type::Union(vs) if vs.iter().any(Type::is_any_val))
}

fn is_number(ty: &Type) -> bool {
    ty.is_numeric()
}

/// Whether any part of `ty` satisfies `hit`, looking through named records.
fn any_part(ty: &Type, seen: &mut Vec<String>, hit: &dyn Fn(&Type) -> bool) -> bool {
    if hit(ty) {
        return true;
    }
    match ty {
        Type::Array(e) => any_part(e, seen, hit),
        Type::FixedArray(es) | Type::Union(es) => es.iter().any(|e| any_part(e, seen, hit)),
        Type::Object { fields, .. } => fields.values().any(|f| any_part(f, seen, hit)),
        Type::Map { value, .. } => any_part(value, seen, hit),
        Type::Named(n) if !seen.contains(n) => {
            seen.push(n.clone());
            Type::named_record_fields(n).is_some_and(|fields| fields.values().any(|f| any_part(f, seen, hit)))
        }
        _ => false,
    }
}

fn holds_map(ty: &Type) -> bool {
    any_part(ty, &mut Vec::new(), &|t| matches!(t, Type::Map { .. }))
}

fn holds_record_list(ty: &Type) -> bool {
    any_part(ty, &mut Vec::new(), &|t| Type::sealed_array_elem(t).is_some())
}

/// Whether `ty` is a list or map of a discriminated union, whose values typed code reads by copying.
fn is_union_container(ty: &Type) -> bool {
    match ty {
        Type::Array(e) => Type::sum_type_or_null(e),
        Type::Map { value, .. } => Type::sum_type_or_null(value),
        _ => false,
    }
}

pub(crate) fn holds_union_container(ty: &Type) -> bool {
    any_part(ty, &mut Vec::new(), &is_union_container)
}

/// Whether typed code for `ty` may read storage that `is` accepted but did not give it.
fn needs_dynamic(ty: &Type) -> bool {
    any_part(ty, &mut Vec::new(), &|t| match t {
        Type::Map { .. } => true,
        Type::Array(e) => is_number(e),
        Type::FixedArray(es) => es.iter().any(is_number),
        _ => false,
    })
}

/// Whether a value leaving a chain at type `ty` may need other storage. A record is included only
/// with `records`, when it holds a map.
fn escapes_as_other_storage(ty: &Type, records: bool) -> bool {
    match ty {
        Type::Map { .. } => true,
        Type::Array(e) => {
            is_number(e) || Type::sealed_array_elem(ty).is_some() || is_union_container(ty) || escapes_as_other_storage(e, true)
        }
        Type::FixedArray(es) => es.iter().any(|e| is_number(e) || escapes_as_other_storage(e, true)),
        Type::Union(vs) => vs.iter().any(|v| escapes_as_other_storage(v, records) || is_plain_list(v)),
        Type::Object { .. } | Type::Named(_) => records && (holds_map(ty) || holds_record_list(ty) || holds_union_container(ty)),
        _ => false,
    }
}

/// Whether an `AnyVal` converted to `ty` may share a list or map its owner declared with wider
/// elements.
pub(crate) fn may_share_wider(ty: &Type) -> bool {
    match ty {
        Type::Array(e) => !e.is_any_val(),
        Type::Map { value, .. } => !value.is_any_val(),
        Type::FixedArray(es) => es.iter().any(|e| {
            any_part(e, &mut Vec::new(), &|t| matches!(t, Type::Array(_) | Type::Map { .. } | Type::Object { .. } | Type::Named(_)))
        }),
        Type::Union(vs) => vs.iter().any(may_share_wider),
        _ => false,
    }
}

/// Whether `ty` is a list whose storage `is` accepts as it stands, but which its owner may have
/// declared with wider elements.
fn is_plain_list(ty: &Type) -> bool {
    let list = match ty {
        Type::Array(e) => !e.is_any_val(),
        Type::FixedArray(es) => es.iter().any(|e| matches!(e, Type::Array(_) | Type::Map { .. })),
        _ => false,
    };
    list && !escapes_as_other_storage(ty, true)
}

/// The type `slot` is stored at.
fn stored_type(slot: usize, builder: &FuncBuilder, ctx: &LowerCtx) -> Option<Type> {
    if let Some(cell) = builder.cell_slots.get(&slot) {
        return Some(cell.clone());
    }
    if let Some(t) = builder.slots.get(&slot) {
        return builder.temp_types.get(t).cloned();
    }
    ctx.global_val_slots.get(&slot).cloned()
}

/// `expr` as the read of its binding at the dynamic type it is stored at, when `expr` is a name
/// narrowed to a type `wanted` accepts.
fn narrowed_root(expr: &TypedExpr, wanted: &dyn Fn(&Type) -> bool, builder: &FuncBuilder, ctx: &LowerCtx) -> Option<TypedExpr> {
    let TypedExpr::LocalGet { slot, ty, span } = expr else { return None };
    if is_dynamic(ty) || !wanted(ty) {
        return None;
    }
    let stored = stored_type(*slot, builder, ctx).filter(is_dynamic)?;
    Some(TypedExpr::LocalGet { slot: *slot, ty: stored, span: *span })
}

/// The object of an access, without the coercion that reads it at a narrower type.
fn peel(expr: &TypedExpr) -> &TypedExpr {
    match expr {
        TypedExpr::Coerce { expr, from, .. } if is_dynamic(from) => peel(expr),
        other => other,
    }
}

/// `expr` (an access rooted at a narrowed name) as the same access on the `AnyVal`, with whether
/// any level of it needs that.
fn dynamic_access(expr: &TypedExpr, builder: &FuncBuilder, ctx: &LowerCtx) -> Option<(TypedExpr, bool)> {
    let (object, key, result) = match expr {
        TypedExpr::Index { object, key, result_type, .. } => (object, (**key).clone(), result_type),
        TypedExpr::FieldGet { object, field, result_type, span } => {
            let key = TypedExpr::StringLit(field.clone(), Type::StrLit(field.clone()), *span);
            (object, key, result_type)
        }
        _ => return None,
    };
    let object = peel(object);
    let (object, needed) = match narrowed_root(object, &|_| true, builder, ctx) {
        Some(root) => (root, needs_dynamic(&object.ty())),
        None => dynamic_access(object, builder, ctx)?,
    };
    let read = TypedExpr::Index {
        object: Box::new(object),
        key: Box::new(key),
        result_type: Type::TypeVar(u32::MAX),
        span: expr.span(),
    };
    Some((read, needed || needs_dynamic(result)))
}

/// Read the `AnyVal` expression `source` as a `want`: through `lin_view_as` if `want` may need
/// other storage.
fn read_as(source: &TypedExpr, want: &Type, records: bool, builder: &mut FuncBuilder, ctx: &mut LowerCtx) -> Temp {
    let mut value = lower_expr(source, builder, ctx);
    let mut from = source.ty();
    if escapes_as_other_storage(want, records) {
        let boxed = builder.alloc_temp(Type::TypeVar(u32::MAX));
        builder.emit(Instruction::CallIntrinsic {
            dst: boxed,
            intrinsic: Intrinsic::FromJson { target: Box::new(want.clone()), named_defs: named_defs(want), view: true, from_file: false },
            args: vec![value],
            ret_ty: Type::TypeVar(u32::MAX),
        });
        value = boxed;
        from = Type::TypeVar(u32::MAX);
    }
    if want.is_any_val() {
        return value;
    }
    let slot = ctx.fresh_slot();
    builder.slots.insert(slot, value);
    let span = source.span();
    let coerced = TypedExpr::Coerce {
        expr: Box::new(TypedExpr::LocalGet { slot, ty: from.clone(), span }),
        from,
        to: want.clone(),
        span,
    };
    let result = lower_expr(&coerced, builder, ctx);
    builder.slots.remove(&slot);
    result
}

/// The bodies of the named records `ty` reaches, for the descriptor.
fn named_defs(ty: &Type) -> Vec<(String, Type)> {
    let mut seen = Vec::new();
    any_part(ty, &mut seen, &|_| false);
    seen.into_iter()
        .filter_map(|n| {
            let fields = Type::named_record_fields(&n)?;
            Some((n, Type::object_sealing(fields)))
        })
        .collect()
}

/// Lower `expr` if it reads through a narrowed name.
pub(crate) fn lower_read(expr: &TypedExpr, builder: &mut FuncBuilder, ctx: &mut LowerCtx) -> Option<Temp> {
    if let Some(root) = narrowed_root(expr, &|t| escapes_as_other_storage(t, true), builder, ctx) {
        return Some(read_as(&root, &expr.ty(), true, builder, ctx));
    }
    if let Some(root) = narrowed_root(expr, &is_plain_list, builder, ctx) {
        let list = read_as(&root, &expr.ty(), true, builder, ctx);
        let narrowed = builder.alloc_temp(expr.ty());
        builder.emit(Instruction::CallIntrinsic {
            dst: narrowed,
            intrinsic: Intrinsic::Narrow { boxed: false, target: Box::new(expr.ty()) },
            args: vec![list],
            ret_ty: expr.ty(),
        });
        return Some(narrowed);
    }
    let (read, needed) = dynamic_access(expr, builder, ctx)?;
    // Reading an element of a list of records goes to the list itself: its storage may differ.
    (needed || below_record_list(expr, builder, ctx)).then(|| read_as(&read, &expr.ty(), true, builder, ctx))
}

/// The dynamic read of `access` for a write below it: as typed code does, a missing level that is a
/// map of maps is created first. `access` is the typed chain; `None` when no level needs creating.
fn writable(access: &TypedExpr, builder: &FuncBuilder, ctx: &mut LowerCtx) -> Option<TypedExpr> {
    let TypedExpr::Index { object, key, span, .. } = access else { return None };
    let object = peel(object);
    let deeper = writable(object, builder, ctx);
    let level = vivifiable_level_map_ty(&object.ty());
    if deeper.is_none() && level.is_none() {
        return None;
    }
    let parent = match deeper {
        Some(parent) => parent,
        None => match narrowed_root(object, &|_| true, builder, ctx) {
            Some(root) => root,
            None => dynamic_access(object, builder, ctx)?.0,
        },
    };
    let span = *span;
    let any = Type::TypeVar(u32::MAX);
    let (parent_slot, key_slot) = (ctx.fresh_slot(), ctx.fresh_slot());
    let bind = |slot: usize, value: TypedExpr| {
        let ty = value.ty();
        TypedStmt::Val { slot, name: None, value, ty, annotated: false, span }
    };
    let local = |slot: usize, ty: Type| TypedExpr::LocalGet { slot, ty, span };
    let (parent_ty, key_ty) = (parent.ty(), key.ty());
    let read = TypedExpr::Index {
        object: Box::new(local(parent_slot, parent_ty.clone())),
        key: Box::new(local(key_slot, key_ty.clone())),
        result_type: any.clone(),
        span,
    };
    let mut stmts = vec![bind(parent_slot, parent), bind(key_slot, (**key).clone())];
    if let Some(map_ty) = level {
        let empty = TypedExpr::MakeObject {
            fields: Vec::new(),
            spreads: Vec::new(),
            computed_fields: Vec::new(),
            spread_shadows: Vec::new(),
            order: Vec::new(),
            ty: map_ty,
            span,
        };
        let create = TypedExpr::IndexSet {
            object: Box::new(local(parent_slot, parent_ty.clone())),
            key: Box::new(local(key_slot, key_ty)),
            value: Box::new(empty),
            obj_ty: parent_ty,
            span,
        };
        let missing = TypedExpr::Is {
            expr: Box::new(read.clone()),
            pattern: TypedPattern::TypeCheck(Type::Null, span),
            span,
        };
        stmts.push(TypedStmt::Expr(TypedExpr::If {
            cond: Box::new(missing),
            then_br: Box::new(create),
            else_br: Box::new(TypedExpr::NullLit(span)),
            result_type: any.clone(),
            span,
        }));
    }
    Some(TypedExpr::Block { stmts, expr: Box::new(read), ty: any, span })
}

/// Whether `access` reads an element of a list of records, through a narrowed name.
fn below_record_list(access: &TypedExpr, builder: &FuncBuilder, ctx: &LowerCtx) -> bool {
    let (TypedExpr::Index { object, .. } | TypedExpr::FieldGet { object, .. }) = access else { return false };
    let object = peel(object);
    if Type::sealed_array_elem(&object.ty()).is_some() {
        return narrowed_root(object, &|_| true, builder, ctx).is_some() || dynamic_access(object, builder, ctx).is_some();
    }
    below_record_list(object, builder, ctx)
}

/// Lower an `IndexSet` through a narrowed name.
pub(crate) fn lower_write(expr: &TypedExpr, builder: &mut FuncBuilder, ctx: &mut LowerCtx) -> Option<Temp> {
    let TypedExpr::IndexSet { object, key, value, span, .. } = expr else { return None };
    let target = peel(object);
    // A write below a list of records goes to the list itself, which typed code may read as a copy.
    let writes_dynamically = |t: &Type| needs_dynamic(t) || holds_record_list(t);
    let target = match narrowed_root(target, &writes_dynamically, builder, ctx) {
        Some(root) => root,
        None => {
            let (read, needed) = dynamic_access(target, builder, ctx)?;
            if needed || below_record_list(target, builder, ctx) {
                writable(target, builder, ctx).unwrap_or(read)
            } else {
                return None;
            }
        }
    };
    let obj_ty = target.ty();
    let write = TypedExpr::IndexSet { object: Box::new(target), key: key.clone(), value: value.clone(), obj_ty, span: *span };
    Some(lower_expr(&write, builder, ctx))
}

/// Lower an expression whose use takes a dynamic value (a coercion to one, or interpolation): a
/// chain is read without conversion, as is a name whose narrowed type holds a map.
fn as_dynamic(expr: &TypedExpr, builder: &FuncBuilder, ctx: &LowerCtx) -> Option<TypedExpr> {
    let inner = peel(expr);
    if let Some(root) = narrowed_root(inner, &holds_map, builder, ctx) {
        return Some(root);
    }
    let (read, needed) = dynamic_access(inner, builder, ctx)?;
    needed.then_some(read)
}

pub(crate) fn lower_dynamic_use(expr: &TypedExpr, builder: &mut FuncBuilder, ctx: &mut LowerCtx) -> Option<Temp> {
    match expr {
        TypedExpr::Coerce { expr: inner, to, span, .. } if to.is_any_val() => {
            let source = as_dynamic(inner, builder, ctx)?;
            let from = source.ty();
            let coerced = TypedExpr::Coerce { expr: Box::new(source), from, to: to.clone(), span: *span };
            Some(lower_expr(&coerced, builder, ctx))
        }
        TypedExpr::Coerce { expr: inner, from, to, .. } if is_dynamic(from) && escapes_as_other_storage(to, true) => {
            let (read, needed) = dynamic_access(peel(inner), builder, ctx)?;
            needed.then(|| read_as(&read, to, true, builder, ctx))
        }
        TypedExpr::StringInterp { parts, .. } => {
            // A record holding a map is shown as a function given it would see it.
            let exprs: Vec<TypedExpr> = parts
                .iter()
                .filter_map(|part| match part {
                    TypedStringPart::Expr(e) => Some(e.clone()),
                    _ => None,
                })
                .collect();
            let viewed = view_record_args(&exprs, builder, ctx);
            let mut changed = viewed.is_some();
            let (exprs, slots) = viewed.unwrap_or((exprs, Vec::new()));
            let mut exprs = exprs.into_iter();
            let parts: Vec<TypedStringPart> = parts
                .iter()
                .map(|part| match part {
                    TypedStringPart::Expr(_) => {
                        let e = exprs.next().expect("one per expression part");
                        match as_dynamic(&e, builder, ctx) {
                            Some(source) => {
                                changed = true;
                                TypedStringPart::Expr(source)
                            }
                            None => TypedStringPart::Expr(e),
                        }
                    }
                    other => other.clone(),
                })
                .collect();
            let result = changed.then(|| lower_string_interp(&parts, builder, ctx));
            for slot in slots {
                builder.slots.remove(&slot);
            }
            result
        }
        _ => None,
    }
}

/// A record holding a map is given its map storage before it is passed to a function, whose
/// parameter reads it at its declared layout.
pub(crate) fn view_record_args(args: &[TypedExpr], builder: &mut FuncBuilder, ctx: &mut LowerCtx) -> Option<(Vec<TypedExpr>, Vec<usize>)> {
    let wanted = |t: &Type| !escapes_as_other_storage(t, false) && escapes_as_other_storage(t, true);
    let roots: Vec<Option<TypedExpr>> = args.iter().map(|a| narrowed_root(a, &wanted, builder, ctx)).collect();
    if roots.iter().all(Option::is_none) {
        return None;
    }
    let mut args = args.to_vec();
    let mut slots = Vec::new();
    for (arg, root) in args.iter_mut().zip(roots) {
        if let Some(root) = root {
            let want = arg.ty();
            let value = read_as(&root, &want, true, builder, ctx);
            let slot = ctx.fresh_slot();
            builder.slots.insert(slot, value);
            *arg = TypedExpr::LocalGet { slot, ty: want, span: arg.span() };
            slots.push(slot);
        }
    }
    Some((args, slots))
}
