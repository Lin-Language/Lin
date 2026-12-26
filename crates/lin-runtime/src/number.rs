use crate::pair::Nullable;
use crate::string::LinString;

/// `st.trim().parse()`, with the trim run only when an end of the text can be whitespace.
#[inline(always)]
fn parse_trimmed<T: std::str::FromStr>(st: &str) -> Result<T, T::Err> {
    let b = st.as_bytes();
    // ASCII whitespace, or a byte of a longer character.
    let may_be_blank = |c: &u8| matches!(c, b'\t'..=b'\r' | b' ' | 0x80..);
    let trim = b.first().is_some_and(may_be_blank) || b.last().is_some_and(may_be_blank);
    if trim { st.trim() } else { st }.parse::<T>()
}

/// Value of an all-ASCII-digit byte string of 1..=18 digits (no sign, no whitespace), which is the
/// overwhelmingly common input and cannot overflow `u64`/`i64`. Anything else returns `None` and takes
/// the general `trim().parse()` path, so results are identical.
#[inline(always)]
fn ascii_digits(b: &[u8]) -> Option<u64> {
    if b.is_empty() || b.len() > 18 {
        return None;
    }
    let mut v: u64 = 0;
    for &c in b {
        let d = c.wrapping_sub(b'0');
        if d > 9 {
            return None;
        }
        v = v * 10 + d as u64;
    }
    Some(v)
}

#[inline(always)]
unsafe fn digits_of<'a>(s: *const LinString) -> Option<u64> {
    ascii_digits(std::slice::from_raw_parts((*s).data.as_ptr(), (*s).len as usize))
}

/// The text of a failed parse in a fault message, cut short.
fn quoted(st: &str) -> String {
    const SHOWN: usize = 40;
    match st.char_indices().nth(SHOWN) {
        Some((end, _)) => format!("{:?}...", &st[..end]),
        None => format!("{st:?}"),
    }
}

#[cold]
#[inline(never)]
unsafe fn parse_fault(loc: *const LinString, function: &str, a_type: &str, try_function: &str, st: &str) -> ! {
    crate::fault::runtime_fault_at(loc, &format!("{function}: {} is not {a_type}; {try_function} returns null instead", quoted(st)))
}

/// Each type's `lin_parse_<ty>`, its `_range` twin, which parses the codepoint substring `[start, end)`
/// of a string (as `lin_string_slice` would cut it) without building it, and its `_field` twin, which
/// parses part `index` of `split(s, delimiter)` without building it, for an index in range. Each form
/// has an `_at` variant taking the `path:line:col` of the call for the fault message.
macro_rules! parse_fns {
    ($parse:ident, $at:ident, $range:ident, $range_at:ident, $field:ident, $field_at:ident, $core:ident, $ty:ty, $name:literal, $a_type:literal, $try_name:literal) => {
        #[inline(always)]
        unsafe fn $core(st: &str, loc: *const LinString) -> $ty {
            match <$ty>::try_parse_text(st) {
                Some(v) => v,
                None => parse_fault(loc, $name, $a_type, $try_name, st),
            }
        }

        #[no_mangle]
        pub extern "C-unwind" fn $parse(s: *const LinString) -> $ty {
            unsafe { $core((*s).as_str(), std::ptr::null()) }
        }

        #[no_mangle]
        pub unsafe extern "C-unwind" fn $at(s: *const LinString, loc: *const LinString) -> $ty {
            $core((*s).as_str(), loc)
        }

        #[no_mangle]
        pub extern "C-unwind" fn $range(s: *const LinString, start: i32, end: i32) -> $ty {
            unsafe { $core(crate::string::codepoint_slice_str(s, start, end), std::ptr::null()) }
        }

        #[no_mangle]
        pub unsafe extern "C-unwind" fn $range_at(s: *const LinString, start: i32, end: i32, loc: *const LinString) -> $ty {
            $core(crate::string::codepoint_slice_str(s, start, end), loc)
        }

        #[no_mangle]
        pub unsafe extern "C-unwind" fn $field(s: *const LinString, delimiter: *const LinString, index: i64) -> $ty {
            $core(crate::string::split_field(s, delimiter, index), std::ptr::null())
        }

        #[no_mangle]
        pub unsafe extern "C-unwind" fn $field_at(s: *const LinString, delimiter: *const LinString, index: i64, loc: *const LinString) -> $ty {
            $core(crate::string::split_field(s, delimiter, index), loc)
        }
    };
}

trait TryParseText: Sized {
    fn try_parse_text(st: &str) -> Option<Self>;
}

/// An integer type whose all-digit texts are read directly.
macro_rules! digits_first {
    ($($ty:ty),*) => {$(
        impl TryParseText for $ty {
            #[inline(always)]
            fn try_parse_text(st: &str) -> Option<Self> {
                if let Some(v) = ascii_digits(st.as_bytes()) {
                    if v <= <$ty>::MAX as u64 {
                        return Some(v as $ty);
                    }
                }
                parse_trimmed::<$ty>(st).ok()
            }
        }
    )*};
}

macro_rules! trimmed_only {
    ($($ty:ty),*) => {$(
        impl TryParseText for $ty {
            #[inline(always)]
            fn try_parse_text(st: &str) -> Option<Self> {
                parse_trimmed::<$ty>(st).ok()
            }
        }
    )*};
}

digits_first!(i32, i64, u32, u64);
trimmed_only!(u8, u16, f32, f64);

parse_fns!(lin_parse_int32, lin_parse_int32_at, lin_parse_int32_range, lin_parse_int32_range_at, lin_parse_int32_field, lin_parse_int32_field_at, parse_i32, i32, "parseInt32", "an Int32", "tryParseInt32");
parse_fns!(lin_parse_int64, lin_parse_int64_at, lin_parse_int64_range, lin_parse_int64_range_at, lin_parse_int64_field, lin_parse_int64_field_at, parse_i64, i64, "parseInt64", "an Int64", "tryParseInt64");
parse_fns!(lin_parse_uint8, lin_parse_uint8_at, lin_parse_uint8_range, lin_parse_uint8_range_at, lin_parse_uint8_field, lin_parse_uint8_field_at, parse_u8, u8, "parseUInt8", "a UInt8", "tryParseUInt8");
parse_fns!(lin_parse_uint16, lin_parse_uint16_at, lin_parse_uint16_range, lin_parse_uint16_range_at, lin_parse_uint16_field, lin_parse_uint16_field_at, parse_u16, u16, "parseUInt16", "a UInt16", "tryParseUInt16");
parse_fns!(lin_parse_uint32, lin_parse_uint32_at, lin_parse_uint32_range, lin_parse_uint32_range_at, lin_parse_uint32_field, lin_parse_uint32_field_at, parse_u32, u32, "parseUInt32", "a UInt32", "tryParseUInt32");
parse_fns!(lin_parse_uint64, lin_parse_uint64_at, lin_parse_uint64_range, lin_parse_uint64_range_at, lin_parse_uint64_field, lin_parse_uint64_field_at, parse_u64, u64, "parseUInt64", "a UInt64", "tryParseUInt64");
parse_fns!(lin_parse_float32, lin_parse_float32_at, lin_parse_float32_range, lin_parse_float32_range_at, lin_parse_float32_field, lin_parse_float32_field_at, parse_f32, f32, "parseFloat32", "a Float32", "tryParseFloat32");
parse_fns!(lin_parse_float64, lin_parse_float64_at, lin_parse_float64_range, lin_parse_float64_range_at, lin_parse_float64_field, lin_parse_float64_field_at, parse_f64, f64, "parseFloat64", "a Float64", "tryParseFloat64");

#[no_mangle]
pub extern "C" fn lin_to_int32(v: f64) -> i32 {
    v as i32
}

#[no_mangle]
pub extern "C" fn lin_to_float64(v: i32) -> f64 {
    v as f64
}

/// Explicit Float64 -> Float32 narrowing cast (spec §21). There is no implicit
/// float narrowing, so this is the only way to obtain a Float32 from a computed
/// Float64 (e.g. for big-endian f32 serialization via std/bytes).
#[no_mangle]
pub extern "C" fn lin_to_float32(v: f64) -> f32 {
    v as f32
}

// -------------------------------------------------------------------------
// Explicit narrowing integer casts (spec §21). Each takes the widest
// practical integer input (i64) and truncates to the target width using
// `as`-cast (sign/zero handling per Rust `as` semantics). These back the
// std/number `toUInt8`/`toInt8`/`toUInt16`/`toInt16`/`toUInt32`/`toInt64`/
// `toUInt64` exports and the byte-extraction in std/bytes. The input is taken
// as u64 (the widest unsigned) so any narrower unsigned integer (UInt8/16/32)
// or a masked UInt64 widens into it at the call site without losing range.
// -------------------------------------------------------------------------

#[no_mangle]
pub extern "C" fn lin_to_uint8(v: u64) -> u8 {
    v as u8
}

#[no_mangle]
pub extern "C" fn lin_to_int8(v: u64) -> i8 {
    v as i8
}

#[no_mangle]
pub extern "C" fn lin_to_uint16(v: u64) -> u16 {
    v as u16
}

#[no_mangle]
pub extern "C" fn lin_to_int16(v: u64) -> i16 {
    v as i16
}

#[no_mangle]
pub extern "C" fn lin_to_uint32(v: u64) -> u32 {
    v as u32
}

#[no_mangle]
pub extern "C" fn lin_to_int64(v: u64) -> i64 {
    v as i64
}

#[no_mangle]
pub extern "C" fn lin_to_uint64(v: u64) -> u64 {
    v
}

// -------------------------------------------------------------------------
// Narrowing casts from a SIGNED i64 input (spec §21). The `lin_to_*` family
// above takes u64, so only an *unsigned* value (UInt8/16/32, or a masked
// UInt64) can reach it — a computed `Int64` cannot, because `Int64 -> UInt64`
// is not an implicit coercion (it could wrap a negative). These take i64 so a
// signed/computed integer narrows explicitly. Truncation is two's-complement
// (`as`-cast), so the low bits are identical to the u64 family for the same
// bit pattern; the only difference is the accepted input type. They back the
// `Int64` half of the std/number `toUInt8`/`toInt32`/... overload pairs
// (ADR-014); the `lin_to_*` family above backs the `UInt64` half.
// -------------------------------------------------------------------------

#[no_mangle]
pub extern "C" fn lin_narrow_uint8(v: i64) -> u8 {
    v as u8
}

#[no_mangle]
pub extern "C" fn lin_narrow_int8(v: i64) -> i8 {
    v as i8
}

#[no_mangle]
pub extern "C" fn lin_narrow_uint16(v: i64) -> u16 {
    v as u16
}

#[no_mangle]
pub extern "C" fn lin_narrow_int16(v: i64) -> i16 {
    v as i16
}

#[no_mangle]
pub extern "C" fn lin_narrow_uint32(v: i64) -> u32 {
    v as u32
}

#[no_mangle]
pub extern "C" fn lin_narrow_int32(v: i64) -> i32 {
    v as i32
}

#[no_mangle]
pub extern "C" fn lin_narrow_uint64(v: i64) -> u64 {
    v as u64
}

// -------------------------------------------------------------------------
// Float bit-reinterpret intrinsics (spec §27.3). A float's bit pattern
// cannot be obtained by shift-and-mask, so std/bytes needs these to
// (de)serialize floats through UInt8[] buffers.
// -------------------------------------------------------------------------

#[no_mangle]
pub extern "C" fn lin_f32_to_bits(f: f32) -> u32 {
    f.to_bits()
}

#[no_mangle]
pub extern "C" fn lin_f32_from_bits(u: u32) -> f32 {
    f32::from_bits(u)
}

#[no_mangle]
pub extern "C" fn lin_f64_to_bits(f: f64) -> u64 {
    f.to_bits()
}

#[no_mangle]
pub extern "C" fn lin_f64_from_bits(u: u64) -> f64 {
    f64::from_bits(u)
}

#[no_mangle]
pub extern "C-unwind" fn lin_is_int32(s: *const LinString) -> bool {
    unsafe {
        let st = (*s).as_str();
        parse_trimmed::<i32>(st).is_ok()
    }
}

#[no_mangle]
pub unsafe extern "C-unwind" fn lin_is_float64(s: *const LinString) -> bool {
    let st = (*s).as_str();
    parse_trimmed::<f64>(st).is_ok()
}

// -------------------------------------------------------------------------
// Unsigned-integer parse functions.
// -------------------------------------------------------------------------

/// The `tryParse` form of the `_field` parsers.
macro_rules! try_parse_field_fns {
    ($($field:ident, $core:ident;)*) => {$(
        #[no_mangle]
        pub unsafe extern "C" fn $field(s: *const LinString, delimiter: *const LinString, index: i64) -> Nullable {
            $core(crate::string::split_field(s, delimiter, index))
        }
    )*};
}

try_parse_field_fns! {
    lin_pair_try_parse_int32_field, try_i32;
    lin_pair_try_parse_int64_field, try_i64;
    lin_pair_try_parse_uint8_field, try_u8;
    lin_pair_try_parse_uint16_field, try_u16;
    lin_pair_try_parse_uint32_field, try_u32;
    lin_pair_try_parse_uint64_field, try_u64;
    lin_pair_try_parse_float32_field, try_f32;
    lin_pair_try_parse_float64_field, try_f64;
}

fn try_i32(st: &str) -> Nullable {
    if let Some(v) = ascii_digits(st.as_bytes()) {
        if v <= i32::MAX as u64 {
            return Nullable::some(v);
        }
    }
    match parse_trimmed::<i32>(st) {
        Ok(n) => Nullable::some(n as i64 as u64),
        Err(_) => Nullable::NULL,
    }
}

fn try_f64(st: &str) -> Nullable {
    match parse_trimmed::<f64>(st) {
        Ok(f) => Nullable::some(f.to_bits()),
        Err(_) => Nullable::NULL,
    }
}

fn try_u8(st: &str) -> Nullable {
    match parse_trimmed::<u8>(st) {
        Ok(n) => Nullable::some(n as u64),
        Err(_) => Nullable::NULL,
    }
}

fn try_u16(st: &str) -> Nullable {
    match parse_trimmed::<u16>(st) {
        Ok(n) => Nullable::some(n as u64),
        Err(_) => Nullable::NULL,
    }
}

fn try_u32(st: &str) -> Nullable {
    match parse_trimmed::<u32>(st) {
        Ok(n) => Nullable::some(n as u64),
        Err(_) => Nullable::NULL,
    }
}

fn try_u64(st: &str) -> Nullable {
    if let Some(v) = ascii_digits(st.as_bytes()) {
        return Nullable::some(v);
    }
    match parse_trimmed::<u64>(st) {
        Ok(n) => Nullable::some(n),
        Err(_) => Nullable::NULL,
    }
}

fn try_i64(st: &str) -> Nullable {
    if let Some(v) = ascii_digits(st.as_bytes()) {
        return Nullable::some(v);
    }
    match parse_trimmed::<i64>(st) {
        Ok(n) => Nullable::some(n as u64),
        Err(_) => Nullable::NULL,
    }
}

fn try_f32(st: &str) -> Nullable {
    match parse_trimmed::<f32>(st) {
        Ok(f) => Nullable::some((f as f64).to_bits()),
        Err(_) => Nullable::NULL,
    }
}

/// Each `lin_pair_try_parse_<ty>` takes a string; its `_range` twin parses a codepoint substring, as
/// the `parse_fns` twins do.
macro_rules! try_parse_fns {
    ($($parse:ident, $range:ident, $core:ident;)*) => {$(
        #[no_mangle]
        pub unsafe extern "C-unwind" fn $parse(s: *const LinString) -> Nullable {
            $core((*s).as_str())
        }

        #[no_mangle]
        pub unsafe extern "C-unwind" fn $range(s: *const LinString, start: i32, end: i32) -> Nullable {
            $core(crate::string::codepoint_slice_str(s, start, end))
        }
    )*};
}

try_parse_fns! {
    lin_pair_try_parse_int32, lin_pair_try_parse_int32_range, try_i32;
    lin_pair_try_parse_float64, lin_pair_try_parse_float64_range, try_f64;
    lin_pair_try_parse_uint8, lin_pair_try_parse_uint8_range, try_u8;
    lin_pair_try_parse_uint16, lin_pair_try_parse_uint16_range, try_u16;
    lin_pair_try_parse_uint32, lin_pair_try_parse_uint32_range, try_u32;
    lin_pair_try_parse_uint64, lin_pair_try_parse_uint64_range, try_u64;
    lin_pair_try_parse_int64, lin_pair_try_parse_int64_range, try_i64;
    lin_pair_try_parse_float32, lin_pair_try_parse_float32_range, try_f32;
}

#[cfg(test)]
mod ascii_digits_tests {
    use super::ascii_digits;

    #[test]
    fn matches_general_parse_for_digit_strings() {
        for s in ["0", "7", "42", "007", "2147483647", "2147483648", "999999999999999999", "123456789012345678"] {
            assert_eq!(ascii_digits(s.as_bytes()), Some(s.parse::<u64>().unwrap()), "{s}");
        }
    }

    #[test]
    fn declines_everything_else() {
        for s in ["", "-1", "+1", " 1", "1 ", "1_0", "1.5", "a", "１２", "1234567890123456789"] {
            assert_eq!(ascii_digits(s.as_bytes()), None, "{s:?}");
        }
    }
}

#[cfg(test)]
mod range_parse_tests {
    use super::*;
    use crate::string::{lin_string_from_bytes, lin_string_release, lin_string_slice};

    const INPUTS: &[&str] = &[
        "", "0", "7", "42", "007", "  42  ", "-17", "+9", "2147483647", "2147483648", "-2147483648",
        "-2147483649", "99999999999999999999", "1 2", "12abc", "abc", "3.5", "-0.25e3", "1e400",
        "1, 22, -333", "x-12y", "  \t99\n", "é42é", "日本語123", "12日本", "١٢٣", "4294967295",
        "18446744073709551615", "9223372036854775807", "-9223372036854775809", "255", "256", "65536",
        "nan", "inf", "-inf",
    ];

    fn pair(n: Nullable) -> (bool, u64) {
        (n.is_null, n.value)
    }

    fn bounds(len: i32) -> Vec<i32> {
        let mut v = vec![i32::MIN, -1000, -len - 1, -len, -2, -1, 0, 1, 2, len - 1, len, len + 1, 1000, i32::MAX];
        v.sort();
        v.dedup();
        v
    }

    macro_rules! check {
        ($parse:expr, $range:expr) => {
            unsafe {
                for input in INPUTS {
                    let s = lin_string_from_bytes(input.as_ptr(), input.len());
                    let n = input.chars().count() as i32;
                    for &a in &bounds(n) {
                        for &b in &bounds(n) {
                            let cut = lin_string_slice(s, a, b);
                            let expect = $parse(cut);
                            lin_string_release(cut);
                            assert_eq!($range(s, a, b), expect, "{input:?} [{a}, {b})");
                        }
                    }
                    lin_string_release(s);
                }
            }
        };
    }

    #[test]
    fn range_parse_equals_slice_then_parse() {
        check!(|s| pair(lin_pair_try_parse_int32(s)), |s, a, b| pair(lin_pair_try_parse_int32_range(s, a, b)));
        check!(|s| pair(lin_pair_try_parse_float64(s)), |s, a, b| pair(lin_pair_try_parse_float64_range(s, a, b)));
        check!(|s| pair(lin_pair_try_parse_uint8(s)), |s, a, b| pair(lin_pair_try_parse_uint8_range(s, a, b)));
        check!(|s| pair(lin_pair_try_parse_uint16(s)), |s, a, b| pair(lin_pair_try_parse_uint16_range(s, a, b)));
        check!(|s| pair(lin_pair_try_parse_uint32(s)), |s, a, b| pair(lin_pair_try_parse_uint32_range(s, a, b)));
        check!(|s| pair(lin_pair_try_parse_uint64(s)), |s, a, b| pair(lin_pair_try_parse_uint64_range(s, a, b)));
        check!(|s| pair(lin_pair_try_parse_int64(s)), |s, a, b| pair(lin_pair_try_parse_int64_range(s, a, b)));
        check!(|s| pair(lin_pair_try_parse_float32(s)), |s, a, b| pair(lin_pair_try_parse_float32_range(s, a, b)));
        check!(|s: *mut crate::string::LinString| <i32>::try_parse_text((*s).as_str()).map(i32::to_le_bytes), |s, a, b| <i32>::try_parse_text(crate::string::codepoint_slice_str(s, a, b)).map(i32::to_le_bytes));
        check!(|s: *mut crate::string::LinString| <i64>::try_parse_text((*s).as_str()).map(i64::to_le_bytes), |s, a, b| <i64>::try_parse_text(crate::string::codepoint_slice_str(s, a, b)).map(i64::to_le_bytes));
        check!(|s: *mut crate::string::LinString| <u8>::try_parse_text((*s).as_str()).map(u8::to_le_bytes), |s, a, b| <u8>::try_parse_text(crate::string::codepoint_slice_str(s, a, b)).map(u8::to_le_bytes));
        check!(|s: *mut crate::string::LinString| <u16>::try_parse_text((*s).as_str()).map(u16::to_le_bytes), |s, a, b| <u16>::try_parse_text(crate::string::codepoint_slice_str(s, a, b)).map(u16::to_le_bytes));
        check!(|s: *mut crate::string::LinString| <u32>::try_parse_text((*s).as_str()).map(u32::to_le_bytes), |s, a, b| <u32>::try_parse_text(crate::string::codepoint_slice_str(s, a, b)).map(u32::to_le_bytes));
        check!(|s: *mut crate::string::LinString| <u64>::try_parse_text((*s).as_str()).map(u64::to_le_bytes), |s, a, b| <u64>::try_parse_text(crate::string::codepoint_slice_str(s, a, b)).map(u64::to_le_bytes));
        check!(|s: *mut crate::string::LinString| <f32>::try_parse_text((*s).as_str()).map(f32::to_le_bytes), |s, a, b| <f32>::try_parse_text(crate::string::codepoint_slice_str(s, a, b)).map(f32::to_le_bytes));
        check!(|s: *mut crate::string::LinString| <f64>::try_parse_text((*s).as_str()).map(f64::to_le_bytes), |s, a, b| <f64>::try_parse_text(crate::string::codepoint_slice_str(s, a, b)).map(f64::to_le_bytes));
    }
}

#[cfg(test)]
mod parse_trimmed_tests {
    use super::parse_trimmed;

    #[test]
    fn agrees_with_trimming_first() {
        let blanks = ["", " ", "\t", "\n", "\u{b}", "\u{c}", "\r", "\u{1c}", "\u{85}", "\u{a0}", "\u{2003}", "\u{3000}", "x", "\u{e9}"];
        for body in ["", "0", "42", "-7", "+3", "1.5", "inf", "NaN", "1 2", "abc", "99999999999999999999"] {
            for before in blanks {
                for after in blanks {
                    let st = format!("{before}{body}{after}");
                    assert_eq!(parse_trimmed::<i64>(&st).ok(), st.trim().parse::<i64>().ok(), "{st:?}");
                    assert_eq!(parse_trimmed::<u8>(&st).ok(), st.trim().parse::<u8>().ok(), "{st:?}");
                    assert_eq!(parse_trimmed::<f64>(&st).ok().map(f64::to_bits), st.trim().parse::<f64>().ok().map(f64::to_bits), "{st:?}");
                }
            }
        }
    }
}
