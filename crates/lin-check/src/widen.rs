use crate::types::Type;

pub fn widen_numeric(left: &Type, right: &Type) -> Option<Type> {
    if !left.is_numeric() || !right.is_numeric() {
        return None;
    }
    if left == right {
        return Some(left.clone());
    }

    match (left.is_float(), right.is_float()) {
        (true, true) => Some(widen_two_floats(left, right)),
        (true, false) => Some(widen_int_float(right, left)),
        (false, true) => Some(widen_int_float(left, right)),
        (false, false) => Some(widen_two_ints(left, right)),
    }
}

fn widen_two_floats(a: &Type, b: &Type) -> Type {
    let wa = a.bit_width().unwrap();
    let wb = b.bit_width().unwrap();
    if wa >= wb { a.clone() } else { b.clone() }
}

fn widen_int_float(int_ty: &Type, float_ty: &Type) -> Type {
    let int_bits = int_ty.bit_width().unwrap();
    let float_bits = float_ty.bit_width().unwrap();
    if float_bits >= 64 || (float_bits >= 32 && int_bits <= 24) {
        return float_ty.clone();
    }
    Type::Float64
}

fn widen_two_ints(a: &Type, b: &Type) -> Type {
    match (a.is_signed(), b.is_signed()) {
        (true, true) | (false, false) => {
            let wa = a.bit_width().unwrap();
            let wb = b.bit_width().unwrap();
            if wa >= wb { a.clone() } else { b.clone() }
        }
        _ => {
            let wa = a.bit_width().unwrap();
            let wb = b.bit_width().unwrap();
            let max_bits = wa.max(wb);
            match max_bits {
                8 => Type::Int16,
                16 => Type::Int32,
                32 => Type::Int64,
                _ => Type::Int64,
            }
        }
    }
}

/// First id of the derived type variables: the join of a `Number`-bounded variable with a concrete numeric
/// (`if n > 0 then n else 300`). The id encodes the variable and the other branch's type, so it needs no
/// registry and survives serialization and cross-module cloning.
pub const DERIVED_TV_BASE: u32 = 0x2000_0000;

/// Generic variable ids below this can have a derived variable (the encoding spends 4 bits on the other type).
const DERIVED_SOURCE_LIMIT: u32 = 1 << 24;

const DERIVED_NUMERIC: [Type; 10] = [
    Type::Int8,
    Type::Int16,
    Type::Int32,
    Type::Int64,
    Type::UInt8,
    Type::UInt16,
    Type::UInt32,
    Type::UInt64,
    Type::Float32,
    Type::Float64,
];

/// The derived variable standing for `join(TypeVar(tv), other)`; `tv` itself being derived joins to itself.
pub fn derived_join_tv(tv: u32, other: &Type) -> Option<u32> {
    if is_derived_tv(tv) {
        return Some(tv);
    }
    if tv >= DERIVED_SOURCE_LIMIT {
        return None;
    }
    let code = DERIVED_NUMERIC.iter().position(|t| t == other)? as u32;
    Some(DERIVED_TV_BASE + tv * 16 + code)
}

pub fn is_derived_tv(id: u32) -> bool {
    id >= DERIVED_TV_BASE && id - DERIVED_TV_BASE < DERIVED_SOURCE_LIMIT * 16 && ((id - DERIVED_TV_BASE) % 16) < 10
}

/// What the concrete program's `if` gives for branches `a` and `b`: the one the other is assignable to.
pub fn concrete_numeric_join(a: &Type, b: &Type) -> Type {
    if a == b {
        return a.clone();
    }
    if crate::compat::is_compatible(a, b) {
        b.clone()
    } else if crate::compat::is_compatible(b, a) {
        a.clone()
    } else {
        Type::flatten_union(vec![a.clone(), b.clone()])
    }
}

/// Resolve a derived variable from the binding of the variable it derives from. A binding that is not a
/// concrete numeric (the `AnyVal` wildcard) is the join itself.
pub fn resolve_derived_tv(id: u32, lookup: impl Fn(u32) -> Option<Type>) -> Option<Type> {
    if !is_derived_tv(id) {
        return None;
    }
    let off = id - DERIVED_TV_BASE;
    let (tv, other) = (off / 16, &DERIVED_NUMERIC[(off % 16) as usize]);
    let bound = lookup(tv)?;
    Some(match bound {
        Type::TypeVar(inner) if inner != u32::MAX => derived_join_tv(inner, other).map(Type::TypeVar).unwrap_or(bound),
        b if b.is_numeric() => concrete_numeric_join(&b, other),
        b => b,
    })
}
