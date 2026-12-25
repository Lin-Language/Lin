//! The record fields a program writes, which decides how some recursive unions are held
//! (PERFORMANCE.md § Recursive unions with literal-union fields).

use std::collections::HashSet;

use lin_check::typed_ir::{TypedExpr, TypedModule, TypedStmt};
use lin_check::types::Type;

use crate::container_safety::for_each_child;

#[derive(Default)]
pub struct Written {
    pub names: HashSet<String>,
    /// A write whose field cannot be told: a computed key on a record, or a foreign function that is
    /// handed one.
    pub unknown: bool,
}

pub fn written_fields<'a>(modules: impl Iterator<Item = &'a TypedModule>) -> Written {
    let mut out = Written::default();
    for module in modules {
        for stmt in &module.statements {
            match stmt {
                TypedStmt::Val { value, .. }
                | TypedStmt::Var { value, .. }
                | TypedStmt::Destructure { value, .. }
                | TypedStmt::ArrayDestructure { value, .. }
                | TypedStmt::Expr(value) => expr(value, &mut out),
                TypedStmt::ForeignImport { path, bindings, .. } => {
                    if path != "lin-runtime" && bindings.iter().any(|b| takes_record(&b.ty)) {
                        out.unknown = true;
                    }
                }
                TypedStmt::Import { .. } => {}
            }
        }
    }
    out
}

fn expr(e: &TypedExpr, out: &mut Written) {
    if let TypedExpr::IndexSet { key, obj_ty, .. } = e {
        if may_be_record(obj_ty) {
            match key.as_ref() {
                TypedExpr::StringLit(name, _, _) => {
                    out.names.insert(name.clone());
                }
                key if key.ty().is_integer() => {}
                _ => out.unknown = true,
            }
        }
    }
    for_each_child(e, &mut |child| expr(child, out));
}

/// Whether a write to a value of this type may be a write to a record's field.
fn may_be_record(ty: &Type) -> bool {
    match ty {
        Type::Array(_) | Type::FixedArray(_) | Type::Map { .. } | Type::Null => false,
        Type::Union(members) => members.iter().any(may_be_record),
        _ => true,
    }
}

fn takes_record(ty: &Type) -> bool {
    match ty {
        Type::Function { params, ret, .. } => params.iter().any(takes_record) || takes_record(ret),
        Type::Object { .. } | Type::Union(_) | Type::Named(_) | Type::TypeVar(_) => true,
        Type::Array(t) => takes_record(t),
        _ => ty.is_any_val(),
    }
}
