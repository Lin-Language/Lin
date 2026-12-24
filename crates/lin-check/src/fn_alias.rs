//! Top-level `val`s that only give a function another name, so that a call through one can call the
//! function itself.

use std::collections::HashMap;

use crate::typed_ir::{TypedExpr, TypedModule, TypedStmt};
use crate::types::Type;

/// One binding on the way from an alias to its function.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct Hop {
    /// The import path of the module that binds it; `None` for the module holding the alias.
    pub module: Option<String>,
    pub symbol: String,
}

#[derive(Debug, Clone)]
pub struct FnAlias {
    /// What the `val` names, through each further alias; the last is the function.
    pub hops: Vec<Hop>,
    /// The function's slot, where it is one of this module's.
    pub local: Option<usize>,
}

/// The aliases among a module's top-level `val`s, by slot. A `val` of another type than what it
/// names wraps it, and a generic function has no one symbol to call, so neither is an alias. Nor is
/// a name for anything of the standard library, whose calls are lowered by the symbol's name.
pub fn function_aliases(module: &TypedModule) -> HashMap<usize, FnAlias> {
    let mut functions: HashMap<usize, FnAlias> = HashMap::new();
    let mut aliases = HashMap::new();
    for statement in &module.statements {
        match statement {
            TypedStmt::Import { path, bindings, .. } if !path.starts_with("std/") => {
                for b in bindings {
                    let symbol = if b.is_value { None } else { Some(b.symbol.as_ref().unwrap_or(&b.name)) };
                    let mut hops = vec![Hop { module: Some(path.clone()), symbol: symbol.unwrap_or(&b.name).clone() }];
                    if b.is_value {
                        if b.alias.is_empty() {
                            continue;
                        }
                        hops.extend(b.alias.iter().cloned());
                    } else if !matches!(b.ty, Type::Function { .. }) {
                        continue;
                    }
                    functions.insert(b.slot, FnAlias { hops, local: None });
                }
            }
            TypedStmt::Val { slot, value: TypedExpr::Function { name: Some(symbol), .. }, .. } => {
                let hops = vec![Hop { module: None, symbol: symbol.clone() }];
                functions.insert(*slot, FnAlias { hops, local: Some(*slot) });
            }
            TypedStmt::Val { slot, value: TypedExpr::LocalGet { slot: named, ty: named_ty, .. }, ty, name: Some(name), .. } => {
                let Some(function) = functions.get(named) else { continue };
                if ty != named_ty || !matches!(ty, Type::Function { .. }) || is_generic(ty) {
                    continue;
                }
                let alias = function.clone();
                let mut hops = vec![Hop { module: None, symbol: name.clone() }];
                hops.extend(alias.hops.iter().cloned());
                functions.insert(*slot, FnAlias { hops, local: alias.local });
                aliases.insert(*slot, alias);
            }
            _ => {}
        }
    }
    aliases
}

/// Whether `ty` holds a type variable other than `AnyVal`.
fn is_generic(ty: &Type) -> bool {
    match ty {
        Type::TypeVar(n) => *n != u32::MAX,
        Type::Array(t) | Type::Iterator(t) | Type::Stream(t) | Type::Shared(t) | Type::Promise(t) => is_generic(t),
        Type::FixedArray(ts) | Type::Opaque(_, ts) | Type::Union(ts) => ts.iter().any(is_generic),
        Type::Object { fields, .. } => fields.values().any(is_generic),
        Type::Map { key, value, .. } => is_generic(key) || is_generic(value),
        Type::Function { params, ret, .. } => params.iter().any(is_generic) || is_generic(ret),
        _ => false,
    }
}
