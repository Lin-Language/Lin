//! `std/bignum` runtime support: arbitrary-precision signed integers (`BigInt`) backed by
//! `num_bigint::BigInt`.
//!
//! A value that fits `i64` is held in the box itself and computed with checked machine arithmetic;
//! only one that does not fit holds a `num_bigint::BigInt`. A value has exactly one of the two forms.
//!
//! A `BigInt` is an **opaque, immutable, refcounted heap handle** in the `Timer`/`Stream`/`Shared`
//! family (bignum-decimal proposal §"Opaque-handle representation"). The Rust value lives in a
//! heap-allocated `BigNumBox` (an `AtomicU32` refcount + the `BigInt`), wrapped in a
//! `TaggedVal*(TAG_BIGNUM)` so it flows through the universal boxed-value representation. Its RC
//! dispatches through the tag-aware `lin_tagged_retain`/`lin_tagged_release` (whose `TAG_BIGNUM`
//! arms call `lin_bignum_retain_box`/`lin_bignum_release_box`); the final drop frees the box.
//!
//! Ownership contract (the recurring UAF/double-free class — verify under ASan):
//!   * Every operation `std/bignum` declares borrows its `BigInt` argument(s) (no retain) and returns
//!     a FRESH +1-owned handle, exactly the standard owned-call-result contract.
//!   * The `_take` / `_int` forms (emitted by `lin_ir::bignum_fuse`) also consume the references
//!     their `take` bits name, and may return a consumed operand's box holding the result. Only a box
//!     with no other reference is written, so a value is immutable to everything that can read it.
//!   * Fallible operations (`parse`, `div`, `mod`, `pow`, `modPow`, `toInt64`) return the canonical
//!     `{ "type": "error", "message": … }` tagged object on failure, discriminated by `is Error`.
//!
//! Cross-thread transfer is DEFERRED (proposal §"Opaque-handle"): a `BigInt` is a raw pointer that
//! cannot be shared across a worker boundary, so the deep-copy thread-transfer path does not wire
//! `TAG_BIGNUM`. Sending one to a worker is unsupported for v1 (money/bignum math is main-thread).

use crate::fs::make_error_tagged;
use crate::string::{LinString, lin_string_from_bytes};
use crate::tagged::{alloc_tagged, lin_tagged_release, TaggedVal, TAG_BIGNUM};

use num_bigint::BigInt;
use num_traits::{Signed, ToPrimitive, Zero, One};
use std::alloc::Layout;
use std::borrow::Cow;
use std::str::FromStr;
use std::sync::atomic::{AtomicU32, Ordering};

/// A value in its one form: `Big` only for what `i64` cannot hold.
enum Num {
    Small(i64),
    Big(BigInt),
}

impl Num {
    fn from_big(v: BigInt) -> Num {
        match v.to_i64() {
            Some(n) => Num::Small(n),
            None => Num::Big(v),
        }
    }

    #[cold]
    fn from_i128(v: i128) -> Num {
        match i64::try_from(v) {
            Ok(n) => Num::Small(n),
            Err(_) => Num::Big(BigInt::from(v)),
        }
    }

    fn big(&self) -> Cow<'_, BigInt> {
        match self {
            Num::Small(n) => Cow::Owned(BigInt::from(*n)),
            Num::Big(v) => Cow::Borrowed(v),
        }
    }

    fn is_zero(&self) -> bool {
        matches!(self, Num::Small(0))
    }

    fn signum(&self) -> i32 {
        match self {
            Num::Small(n) => n.signum() as i32,
            Num::Big(v) if v.is_negative() => -1,
            Num::Big(_) => 1,
        }
    }

    fn cmp(&self, other: &Num) -> std::cmp::Ordering {
        match (self, other) {
            (Num::Small(x), Num::Small(y)) => x.cmp(y),
            (Num::Big(x), Num::Big(y)) => x.cmp(y),
            // A `Big` lies outside every `Small`, on the side its sign says.
            (Num::Big(_), Num::Small(_)) => self.signum().cmp(&0),
            (Num::Small(_), Num::Big(_)) => 0.cmp(&other.signum()),
        }
    }

    #[inline]
    fn add(&self, other: &Num) -> Num {
        match (self, other) {
            (Num::Small(x), Num::Small(y)) => match x.checked_add(*y) {
                Some(n) => Num::Small(n),
                None => Num::from_i128(*x as i128 + *y as i128),
            },
            (Num::Big(x), Num::Small(y)) | (Num::Small(y), Num::Big(x)) => Num::from_big(x + *y),
            (Num::Big(x), Num::Big(y)) => Num::from_big(x + y),
        }
    }

    #[inline]
    fn sub(&self, other: &Num) -> Num {
        match (self, other) {
            (Num::Small(x), Num::Small(y)) => match x.checked_sub(*y) {
                Some(n) => Num::Small(n),
                None => Num::from_i128(*x as i128 - *y as i128),
            },
            (Num::Big(x), Num::Small(y)) => Num::from_big(x - *y),
            (Num::Small(x), Num::Big(y)) => Num::from_big(*x - y),
            (Num::Big(x), Num::Big(y)) => Num::from_big(x - y),
        }
    }

    #[inline]
    fn mul(&self, other: &Num) -> Num {
        match (self, other) {
            (Num::Small(x), Num::Small(y)) => match x.checked_mul(*y) {
                Some(n) => Num::Small(n),
                None => Num::from_i128(*x as i128 * *y as i128),
            },
            (Num::Big(x), Num::Small(y)) | (Num::Small(y), Num::Big(x)) => Num::from_big(x * *y),
            (Num::Big(x), Num::Big(y)) => Num::from_big(x * y),
        }
    }

    /// Truncating quotient; `other` is not zero.
    fn div(&self, other: &Num) -> Num {
        match (self, other) {
            // `checked_div` declines only `i64::MIN / -1`.
            (Num::Small(x), Num::Small(y)) => match x.checked_div(*y) {
                Some(q) => Num::Small(q),
                None => Num::from_i128(*x as i128 / *y as i128),
            },
            (Num::Big(x), Num::Small(y)) => Num::from_big(x / *y),
            _ => Num::from_big(&*self.big() / &*other.big()),
        }
    }

    /// Remainder with the sign of `self`; `other` is not zero.
    fn rem(&self, other: &Num) -> Num {
        match (self, other) {
            // `checked_rem` declines only `i64::MIN % -1`, which is 0.
            (Num::Small(x), Num::Small(y)) => Num::Small(x.checked_rem(*y).unwrap_or(0)),
            (Num::Big(x), Num::Small(y)) => Num::from_big(x % *y),
            _ => Num::from_big(&*self.big() % &*other.big()),
        }
    }

    fn neg(&self) -> Num {
        match self {
            Num::Small(n) => Num::from_i128(-(*n as i128)),
            Num::Big(v) => Num::from_big(-v),
        }
    }

    fn abs(&self) -> Num {
        match self {
            Num::Small(n) => Num::from_i128((*n as i128).abs()),
            Num::Big(v) => Num::from_big(v.abs()),
        }
    }

    fn to_i64(&self) -> Option<i64> {
        match self {
            Num::Small(n) => Some(*n),
            Num::Big(_) => None,
        }
    }

    fn to_f64(&self) -> f64 {
        match self {
            Num::Small(n) => *n as f64,
            Num::Big(v) => v.to_f64().unwrap_or(f64::INFINITY),
        }
    }

    fn to_decimal_string(&self) -> String {
        match self {
            Num::Small(n) => n.to_string(),
            Num::Big(v) => v.to_string(),
        }
    }
}

/// The heap box behind a `BigInt` value. Owns the number and an atomic refcount.
/// Atomic (like `StreamBox`/`SharedBox`) purely as defence against a stray cross-thread touch —
/// the cost is one box, not per-op.
pub struct BigNumBox {
    rc: AtomicU32,
    val: Num,
}

impl BigNumBox {
    /// Allocate a `BigNumBox` over `val`, boxed into a `TaggedVal*(TAG_BIGNUM)` with refcount 1.
    /// The returned pointer is a fresh +1-owned handle.
    unsafe fn new_boxed(val: Num) -> *mut u8 {
        let layout = Layout::new::<BigNumBox>();
        let b = crate::alloc_object(layout) as *mut BigNumBox;
        if b.is_null() {
            std::alloc::handle_alloc_error(layout);
        }
        b.write(BigNumBox { rc: AtomicU32::new(1), val });
        alloc_tagged(TAG_BIGNUM, b as u64)
    }
}

/// Extract the number from a boxed `BigInt` value (TAG_BIGNUM). Returns `None` for null / wrong tag.
unsafe fn borrow(p: *const u8) -> Option<&'static Num> {
    if p.is_null() {
        return None;
    }
    let tv = &*(p as *const TaggedVal);
    if tv.tag != TAG_BIGNUM {
        return None;
    }
    let b = tv.payload as *const BigNumBox;
    if b.is_null() {
        return None;
    }
    Some(&(*b).val)
}

/// Render the value behind a raw `*const BigNumBox` payload as a base-10 `String`. Used by the
/// universal display path (`lin_tagged_to_string`) so accidental interpolation is not `[object]`.
pub unsafe fn bignum_render(payload: *const u8) -> *mut LinString {
    let b = payload as *const BigNumBox;
    if b.is_null() {
        return lin_string_from_bytes(b"0".as_ptr(), 1);
    }
    let s = (*b).val.to_decimal_string();
    crate::string::string_of(s.as_bytes())
}

// ----------------------------------------------------------------------------------------------
// Construction
// ----------------------------------------------------------------------------------------------

/// `bigInt(n)` — exact widen from an `Int64`.
#[no_mangle]
pub unsafe extern "C" fn lin_bignum_from_int64(n: i64) -> *mut u8 {
    BigNumBox::new_boxed(Num::Small(n))
}

/// `parseBigInt(s)` — base-10 parse; `{ type:"error" }` on malformed input.
#[no_mangle]
pub unsafe extern "C" fn lin_bignum_parse(s: *const u8) -> *mut u8 {
    let txt = match crate::fs::resolve_lin_str(s) {
        Some(t) => t,
        None => return make_error_tagged("parseBigInt: invalid string"),
    };
    let trimmed = txt.trim();
    match BigInt::from_str(trimmed) {
        Ok(v) => BigNumBox::new_boxed(Num::from_big(v)),
        Err(_) => make_error_tagged(&format!("parseBigInt: not a base-10 integer: \"{txt}\"")),
    }
}

/// `zero` — the constant 0.
#[no_mangle]
pub unsafe extern "C" fn lin_bignum_zero() -> *mut u8 {
    BigNumBox::new_boxed(Num::Small(0))
}

/// `one` — the constant 1.
#[no_mangle]
pub unsafe extern "C" fn lin_bignum_one() -> *mut u8 {
    BigNumBox::new_boxed(Num::Small(1))
}

// ----------------------------------------------------------------------------------------------
// Arithmetic (each borrows its args, returns a fresh +1 handle)
// ----------------------------------------------------------------------------------------------

/// Apply a binary op over two borrowed numbers; non-bignum args fault to an Error.
unsafe fn binop(a: *const u8, b: *const u8, name: &str, f: impl FnOnce(&Num, &Num) -> Num) -> *mut u8 {
    match (borrow(a), borrow(b)) {
        (Some(x), Some(y)) => BigNumBox::new_boxed(f(x, y)),
        _ => make_error_tagged(&format!("{name}: argument is not a BigInt")),
    }
}

#[no_mangle]
pub unsafe extern "C" fn lin_bignum_add(a: *const u8, b: *const u8) -> *mut u8 {
    binop(a, b, "add", Num::add)
}

#[no_mangle]
pub unsafe extern "C" fn lin_bignum_sub(a: *const u8, b: *const u8) -> *mut u8 {
    binop(a, b, "sub", Num::sub)
}

#[no_mangle]
pub unsafe extern "C" fn lin_bignum_mul(a: *const u8, b: *const u8) -> *mut u8 {
    binop(a, b, "mul", Num::mul)
}

/// `div(a, b)` — truncating integer division. `Error` on divide-by-zero.
#[no_mangle]
pub unsafe extern "C" fn lin_bignum_div(a: *const u8, b: *const u8) -> *mut u8 {
    match (borrow(a), borrow(b)) {
        (Some(x), Some(y)) => {
            if y.is_zero() {
                return make_error_tagged("div: division by zero");
            }
            BigNumBox::new_boxed(x.div(y))
        }
        _ => make_error_tagged("div: argument is not a BigInt"),
    }
}

/// `mod(a, b)` — remainder matching truncating division. `Error` on divide-by-zero.
#[no_mangle]
pub unsafe extern "C" fn lin_bignum_mod(a: *const u8, b: *const u8) -> *mut u8 {
    match (borrow(a), borrow(b)) {
        (Some(x), Some(y)) => {
            if y.is_zero() {
                return make_error_tagged("mod: division by zero");
            }
            BigNumBox::new_boxed(x.rem(y))
        }
        _ => make_error_tagged("mod: argument is not a BigInt"),
    }
}

/// `pow(a, e)` — raise to an `Int64` exponent. `Error` if `e < 0`.
#[no_mangle]
pub unsafe extern "C" fn lin_bignum_pow(a: *const u8, e: i64) -> *mut u8 {
    let x = match borrow(a) {
        Some(x) => x,
        None => return make_error_tagged("pow: argument is not a BigInt"),
    };
    if e < 0 {
        return make_error_tagged("pow: negative exponent");
    }
    BigNumBox::new_boxed(Num::from_big(x.big().pow(e as u32)))
}

/// `modPow(base, exp, modulus)` — `base^exp mod modulus` without materialising `base^exp`.
/// `Error` if `modulus` is zero or `exp` is negative.
#[no_mangle]
pub unsafe extern "C" fn lin_bignum_modpow(base: *const u8, exp: *const u8, modulus: *const u8) -> *mut u8 {
    match (borrow(base), borrow(exp), borrow(modulus)) {
        (Some(b), Some(e), Some(m)) => {
            if m.is_zero() {
                return make_error_tagged("modPow: modulus is zero");
            }
            if e.signum() < 0 {
                return make_error_tagged("modPow: negative exponent");
            }
            BigNumBox::new_boxed(Num::from_big(b.big().modpow(&e.big(), &m.big())))
        }
        _ => make_error_tagged("modPow: argument is not a BigInt"),
    }
}

/// `neg(a)` — additive inverse.
#[no_mangle]
pub unsafe extern "C" fn lin_bignum_neg(a: *const u8) -> *mut u8 {
    match borrow(a) {
        Some(x) => BigNumBox::new_boxed(x.neg()),
        None => make_error_tagged("neg: argument is not a BigInt"),
    }
}

/// `abs(a)` — absolute value.
#[no_mangle]
pub unsafe extern "C" fn lin_bignum_abs(a: *const u8) -> *mut u8 {
    match borrow(a) {
        Some(x) => BigNumBox::new_boxed(x.abs()),
        None => make_error_tagged("abs: argument is not a BigInt"),
    }
}

// ----------------------------------------------------------------------------------------------
// Forms the compiler emits (`lin_ir::bignum_fuse`): an operand whose reference ends at the call is
// consumed (`take`), and a `bigInt(n)` used only as an operand is passed as `n`.
// ----------------------------------------------------------------------------------------------

/// Store `val` for a call that consumes the references `take` names (bit 0: `a`, bit 1: `b`), into
/// a consumed operand's own box when that was its only reference.
#[inline(always)]
unsafe fn store(val: Num, a: *mut u8, b: *mut u8, take: u32) -> *mut u8 {
    let (take_a, take_b) = (take & 1 != 0, take & 2 != 0);
    if take_a && unshared(a) {
        overwrite(a, val);
        if take_b {
            lin_tagged_release(b);
        }
        a
    } else if take_b && unshared(b) {
        overwrite(b, val);
        if take_a {
            lin_tagged_release(a);
        }
        b
    } else {
        let out = BigNumBox::new_boxed(val);
        consume(a, b, take);
        out
    }
}

unsafe fn consume(a: *mut u8, b: *mut u8, take: u32) {
    if take & 1 != 0 {
        lin_tagged_release(a);
    }
    if take & 2 != 0 {
        lin_tagged_release(b);
    }
}

unsafe fn number_box(p: *mut u8) -> *mut BigNumBox {
    (*(p as *const TaggedVal)).payload as *mut BigNumBox
}

/// Whether `p` is a `BigInt` whose number nothing else refers to.
unsafe fn unshared(p: *mut u8) -> bool {
    borrow(p).is_some() && (*number_box(p)).rc.load(Ordering::Acquire) == 1
}

unsafe fn overwrite(p: *mut u8, val: Num) {
    (*number_box(p)).val = val;
}

#[inline(always)]
unsafe fn take_binop(a: *mut u8, b: *mut u8, take: u32, name: &str, f: impl FnOnce(&Num, &Num) -> Num) -> *mut u8 {
    match (borrow(a), borrow(b)) {
        (Some(x), Some(y)) => {
            let val = f(x, y);
            store(val, a, b, take)
        }
        _ => {
            consume(a, b, take);
            make_error_tagged(&format!("{name}: argument is not a BigInt"))
        }
    }
}

#[inline(always)]
unsafe fn int_binop(a: *mut u8, n: i64, take: u32, name: &str, f: impl FnOnce(&Num, &Num) -> Num) -> *mut u8 {
    match borrow(a) {
        Some(x) => {
            let val = f(x, &Num::Small(n));
            store(val, a, std::ptr::null_mut(), take & 1)
        }
        None => {
            consume(a, std::ptr::null_mut(), take & 1);
            make_error_tagged(&format!("{name}: argument is not a BigInt"))
        }
    }
}

macro_rules! operator_forms {
    ($take:ident, $int:ident, $name:literal, $f:path) => {
        #[no_mangle]
        pub unsafe extern "C" fn $take(a: *mut u8, b: *mut u8, take: u32) -> *mut u8 {
            take_binop(a, b, take, $name, $f)
        }

        #[no_mangle]
        pub unsafe extern "C" fn $int(a: *mut u8, n: i64, take: u32) -> *mut u8 {
            int_binop(a, n, take, $name, $f)
        }
    };
}

operator_forms!(lin_bignum_add_take, lin_bignum_add_int, "add", Num::add);
operator_forms!(lin_bignum_sub_take, lin_bignum_sub_int, "sub", Num::sub);
operator_forms!(lin_bignum_mul_take, lin_bignum_mul_int, "mul", Num::mul);

macro_rules! division_forms {
    ($take:ident, $int:ident, $name:literal, $f:path) => {
        #[no_mangle]
        pub unsafe extern "C" fn $take(a: *mut u8, b: *mut u8, take: u32) -> *mut u8 {
            if borrow(b).is_some_and(Num::is_zero) {
                consume(a, b, take);
                return make_error_tagged(concat!($name, ": division by zero"));
            }
            take_binop(a, b, take, $name, $f)
        }

        #[no_mangle]
        pub unsafe extern "C" fn $int(a: *mut u8, n: i64, take: u32) -> *mut u8 {
            if n == 0 && borrow(a).is_some() {
                consume(a, std::ptr::null_mut(), take & 1);
                return make_error_tagged(concat!($name, ": division by zero"));
            }
            int_binop(a, n, take, $name, $f)
        }
    };
}

division_forms!(lin_bignum_div_take, lin_bignum_div_int, "div", Num::div);
division_forms!(lin_bignum_mod_take, lin_bignum_mod_int, "mod", Num::rem);

#[no_mangle]
pub unsafe extern "C" fn lin_bignum_cmp_int(a: *const u8, n: i64) -> i32 {
    borrow(a).map_or(0, |x| x.cmp(&Num::Small(n)) as i32)
}

// ----------------------------------------------------------------------------------------------
// Comparison (scalar returns: raw i32 / i32-bool)
// ----------------------------------------------------------------------------------------------

/// `cmp(a, b)` — -1 / 0 / 1. (Conveniences eq/lt/… are pure-Lin over this.)
#[no_mangle]
pub unsafe extern "C" fn lin_bignum_cmp(a: *const u8, b: *const u8) -> i32 {
    match (borrow(a), borrow(b)) {
        (Some(x), Some(y)) => x.cmp(y) as i32,
        _ => 0,
    }
}

/// `sign(a)` — -1, 0, or 1.
#[no_mangle]
pub unsafe extern "C" fn lin_bignum_sign(a: *const u8) -> i32 {
    borrow(a).map_or(0, Num::signum)
}

// ----------------------------------------------------------------------------------------------
// Conversion
// ----------------------------------------------------------------------------------------------

/// `toString(a)` — base-10 with a leading `-` if negative. Returns a bare `LinString*` (the
/// `=> String` foreign ABI: NOT a boxed TaggedVal).
#[no_mangle]
pub unsafe extern "C-unwind" fn lin_bignum_to_string(a: *const u8) -> *mut LinString {
    match borrow(a) {
        Some(x) => {
            let s = x.to_decimal_string();
            crate::string::string_of(s.as_bytes())
        }
        None => lin_string_from_bytes(b"0".as_ptr(), 1),
    }
}

/// `toInt64(a)` — `Int64 | Error` (Error if out of `Int64` range). Returns a boxed TaggedVal so the
/// success arm is a boxed Int64 and the failure arm is the Error object (the union is `AnyVal`).
#[no_mangle]
pub unsafe extern "C" fn lin_pair_bignum_to_int64(a: *const u8) -> crate::pair::Tagged {
    crate::pair::Tagged::from_box(bignum_to_int64_boxed(a), crate::tagged::TAG_INT64)
}

unsafe fn bignum_to_int64_boxed(a: *const u8) -> *mut u8 {
    match borrow(a) {
        Some(x) => match x.to_i64() {
            Some(n) => crate::tagged::lin_box_int64(n),
            None => make_error_tagged("toInt64: value out of Int64 range"),
        },
        None => make_error_tagged("toInt64: argument is not a BigInt"),
    }
}

/// `toFloat64(a)` — LOSSY past 2^53; always succeeds. Returns a raw `f64` (the `=> Float64` ABI).
#[no_mangle]
pub unsafe extern "C" fn lin_bignum_to_float64(a: *const u8) -> f64 {
    match borrow(a) {
        Some(x) => x.to_f64(),
        None => 0.0,
    }
}

// ----------------------------------------------------------------------------------------------
// RC box primitives (tag-aware retain/release dispatch lands here)
// ----------------------------------------------------------------------------------------------

/// Atomic retain given the RAW `*const BigNumBox` payload. Called from the `TAG_BIGNUM` arm of the
/// tag-aware retain path. Null-safe.
#[no_mangle]
pub unsafe extern "C" fn lin_bignum_retain_box(b: *const u8) {
    let b = b as *const BigNumBox;
    if !b.is_null() {
        (*b).rc.fetch_add(1, Ordering::Relaxed);
    }
}

/// Atomic release given the RAW `*const BigNumBox` payload. The last reference frees the box (and
/// its `BigInt`). Acquire/Release fences make the final drop see all prior writes. Null-safe.
#[no_mangle]
pub unsafe extern "C" fn lin_bignum_release_box(b: *const u8) {
    let b = b as *const BigNumBox;
    if b.is_null() {
        return;
    }
    // The last reference needs no atomic write: nothing else can reach the box.
    if (*b).rc.load(Ordering::Acquire) == 1 || (*b).rc.fetch_sub(1, Ordering::Release) == 1 {
        std::sync::atomic::fence(Ordering::Acquire);
        drop(Box::from_raw(b as *mut BigNumBox));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn factorial_and_roundtrip() {
        unsafe {
            // 5! = 120 via repeated mul; then parse/toString round-trip.
            let mut acc = lin_bignum_one();
            for i in 1..=5i64 {
                let bi = lin_bignum_from_int64(i);
                let next = lin_bignum_mul(acc, bi);
                crate::tagged::lin_tagged_release(acc);
                crate::tagged::lin_tagged_release(bi);
                acc = next;
            }
            let s = lin_bignum_to_string(acc);
            assert_eq!((*s).as_str(), "120");
            crate::string::lin_string_release(s);
            crate::tagged::lin_tagged_release(acc);
        }
    }

    fn form(n: &Num) -> (bool, BigInt) {
        (matches!(n, Num::Small(_)), n.big().into_owned())
    }

    // The edges of `i64` and `i128`, small numbers, and random ones of every width.
    fn operands() -> Vec<BigInt> {
        let mut out: Vec<BigInt> = Vec::new();
        for edge in [BigInt::from(i64::MIN), BigInt::from(i64::MAX), BigInt::from(i128::MIN), BigInt::from(i128::MAX), BigInt::zero(), BigInt::from(u64::MAX), BigInt::from(1u64 << 53), BigInt::from(1u64 << 32)] {
            for by in -2i64..=2 {
                out.push(&edge + by);
                out.push(-(&edge + by));
            }
        }
        let mut state = 0x9e37_79b9_7f4a_7c15u64;
        let mut next = move || {
            state ^= state << 13;
            state ^= state >> 7;
            state ^= state << 17;
            state
        };
        for _ in 0..160 {
            let bits = next() % 200;
            let mut v = BigInt::zero();
            for _ in 0..4 {
                v = (v << 64u32) + BigInt::from(next());
            }
            v >>= (256 - bits) as u32;
            out.push(if next() & 1 == 0 { v } else { -v });
        }
        out
    }

    #[test]
    fn every_operation_agrees_with_num_bigint_and_keeps_one_form() {
        let canonical = |v: BigInt| (v.to_i64().is_some(), v);
        let values = operands();
        for x in &values {
            let a = Num::from_big(x.clone());
            assert_eq!(form(&a), canonical(x.clone()));
            assert_eq!(form(&a.neg()), canonical(-x), "neg {x}");
            assert_eq!(form(&a.abs()), canonical(x.abs()), "abs {x}");
            assert_eq!(a.signum().cmp(&0), x.cmp(&BigInt::zero()), "sign {x}");
            assert_eq!(a.to_i64(), x.to_i64(), "toInt64 {x}");
            assert_eq!(a.to_f64().to_bits(), x.to_f64().unwrap_or(f64::INFINITY).to_bits(), "toFloat64 {x}");
            assert_eq!(a.to_decimal_string(), x.to_string());
            for y in &values {
                let b = Num::from_big(y.clone());
                assert_eq!(form(&a.add(&b)), canonical(x + y), "{x} + {y}");
                assert_eq!(form(&a.sub(&b)), canonical(x - y), "{x} - {y}");
                assert_eq!(form(&a.mul(&b)), canonical(x * y), "{x} * {y}");
                assert_eq!(a.cmp(&b), x.cmp(y), "{x} cmp {y}");
                if !b.is_zero() {
                    assert_eq!(form(&a.div(&b)), canonical(x / y), "{x} / {y}");
                    assert_eq!(form(&a.rem(&b)), canonical(x % y), "{x} % {y}");
                }
            }
        }
    }

    #[test]
    fn consuming_forms_agree_and_leave_a_shared_operand_alone() {
        type Take = fn(*mut u8, *mut u8, u32) -> *mut u8;
        type Int = fn(*mut u8, i64, u32) -> *mut u8;
        type Exact = fn(&BigInt, &BigInt) -> Option<BigInt>;
        macro_rules! forms {
            ($take:ident, $int:ident, $exact:expr) => {
                (
                    (|a, b, take| unsafe { $take(a, b, take) }) as Take,
                    (|a, n, take| unsafe { $int(a, n, take) }) as Int,
                    $exact as Exact,
                )
            };
        }
        let operators = [
            forms!(lin_bignum_add_take, lin_bignum_add_int, |x, y| Some(x + y)),
            forms!(lin_bignum_sub_take, lin_bignum_sub_int, |x, y| Some(x - y)),
            forms!(lin_bignum_mul_take, lin_bignum_mul_int, |x, y| Some(x * y)),
            forms!(lin_bignum_div_take, lin_bignum_div_int, |x, y| (!y.is_zero()).then(|| x / y)),
            forms!(lin_bignum_mod_take, lin_bignum_mod_int, |x, y| (!y.is_zero()).then(|| x % y)),
        ];
        unsafe {
            let make = |v: &BigInt| BigNumBox::new_boxed(Num::from_big(v.clone()));
            let value = |p: *mut u8| borrow(p).map(|n| n.big().into_owned());
            let values = operands();
            for (i, x) in values.iter().enumerate() {
                for y in values.iter().skip(i % 7).step_by(7) {
                    for (take_form, int_form, exact) in operators {
                        let expected = exact(x, y);
                        for take in 0..4u32 {
                            // A second reference to each operand, so that neither box may be written.
                            for shared in [false, true] {
                                let (a, b) = (make(x), make(y));
                                let held = |p: *mut u8, bit: u32| {
                                    (shared || take & bit == 0).then(|| crate::tagged::lin_tagged_clone(p))
                                };
                                let (a2, b2) = (held(a, 1), held(b, 2));
                                let out = take_form(a, b, take);
                                assert_eq!(value(out), expected, "{x} {y} take {take}");
                                for (kept, was, bit, p) in [(a2, x, 1, a), (b2, y, 2, b)] {
                                    if let Some(kept) = kept {
                                        assert_eq!(value(kept).as_ref(), Some(was));
                                        lin_tagged_release(kept);
                                    }
                                    if take & bit == 0 {
                                        lin_tagged_release(p);
                                    }
                                }
                                lin_tagged_release(out);
                            }
                        }
                        if let Some(n) = y.to_i64() {
                            for take in 0..2u32 {
                                let a = make(x);
                                let out = int_form(a, n, take);
                                assert_eq!(value(out), expected, "{x} {n} take {take}");
                                if take == 0 {
                                    assert_eq!(value(a).as_ref(), Some(x));
                                    lin_tagged_release(a);
                                }
                                lin_tagged_release(out);
                            }
                        }
                    }
                    if let Some(n) = y.to_i64() {
                        let a = make(x);
                        assert_eq!(lin_bignum_cmp_int(a, n), x.cmp(y) as i32);
                        lin_tagged_release(a);
                    }
                }
            }
        }
    }

    #[test]
    fn div_by_zero_is_error() {
        unsafe {
            let a = lin_bignum_from_int64(7);
            let z = lin_bignum_zero();
            let r = lin_bignum_div(a, z);
            // An Error is now TAG_MAP (not TAG_BIGNUM or old TAG_OBJECT).
            assert_eq!(crate::tagged::lin_get_tag(r), crate::tagged::TAG_MAP);
            crate::tagged::lin_tagged_release(a);
            crate::tagged::lin_tagged_release(z);
            crate::tagged::lin_tagged_release(r);
        }
    }

    #[test]
    fn modpow_matches() {
        unsafe {
            // 4^13 mod 497 == 445 (classic RSA worked example).
            let b = lin_bignum_from_int64(4);
            let e = lin_bignum_from_int64(13);
            let m = lin_bignum_from_int64(497);
            let r = lin_bignum_modpow(b, e, m);
            let expected = lin_bignum_from_int64(445);
            assert_eq!(lin_bignum_cmp(r, expected), 0);
            crate::tagged::lin_tagged_release(b);
            crate::tagged::lin_tagged_release(e);
            crate::tagged::lin_tagged_release(m);
            crate::tagged::lin_tagged_release(r);
            crate::tagged::lin_tagged_release(expected);
        }
    }
}
