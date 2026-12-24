//! How literal types are held: the types lowering and code generation see.

use crate::types::Type;

pub fn fits_i32(n: i64) -> bool {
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
            fields: fields.iter().map(|(k, v)| (k.clone(), erase_type(v))).collect(),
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
            Type::Union(out)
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
