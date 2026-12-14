use crate::string::LinString;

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

#[no_mangle]
pub extern "C-unwind" fn lin_parse_int32(s: *const LinString) -> i32 {
    unsafe {
        if let Some(v) = digits_of(s) {
            if v <= i32::MAX as u64 {
                return v as i32;
            }
        }
        let st = (*s).as_str();
        st.trim().parse::<i32>().unwrap_or(0)
    }
}

#[no_mangle]
pub extern "C-unwind" fn lin_parse_float64(s: *const LinString) -> f64 {
    unsafe {
        let st = (*s).as_str();
        st.trim().parse::<f64>().unwrap_or(0.0)
    }
}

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
// (ADR-075); the `lin_to_*` family above backs the `UInt64` half.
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

/// Single-pass `tryParseInt32`: validate + parse `s` in ONE scan, returning a boxed `Int32 | Null`
/// TaggedVal (a null pointer is the `Null` arm; a small int routes through the immortal box cache).
/// Replaces the `if lin_is_int32(s) then lin_parse_int32(s)` two-scan idiom in std/number.
#[no_mangle]
pub unsafe extern "C-unwind" fn lin_try_parse_int32(s: *const LinString) -> *mut u8 {
    if let Some(v) = digits_of(s) {
        if v <= i32::MAX as u64 {
            return crate::tagged::lin_box_int32(v as i32);
        }
    }
    let st = (*s).as_str();
    match st.trim().parse::<i32>() {
        Ok(n) => crate::tagged::lin_box_int32(n),
        Err(_) => std::ptr::null_mut(),
    }
}

/// Single-pass `tryParseFloat64`: validate + parse in ONE scan, returning a boxed `Float64 | Null`
/// (null pointer = `Null`). Replaces the `lin_is_float64` + `lin_parse_float64` two-scan idiom.
#[no_mangle]
pub unsafe extern "C-unwind" fn lin_try_parse_float64(s: *const LinString) -> *mut u8 {
    let st = (*s).as_str();
    match st.trim().parse::<f64>() {
        Ok(f) => crate::tagged::lin_box_float64(f),
        Err(_) => std::ptr::null_mut(),
    }
}

#[no_mangle]
pub extern "C-unwind" fn lin_is_int32(s: *const LinString) -> bool {
    unsafe {
        let st = (*s).as_str();
        st.trim().parse::<i32>().is_ok()
    }
}

#[no_mangle]
pub unsafe extern "C-unwind" fn lin_is_float64(s: *const LinString) -> bool {
    let st = (*s).as_str();
    st.trim().parse::<f64>().is_ok()
}

// -------------------------------------------------------------------------
// Unsigned-integer parse functions.
// -------------------------------------------------------------------------

#[no_mangle]
pub extern "C-unwind" fn lin_parse_uint8(s: *const LinString) -> u8 {
    unsafe { (*s).as_str().trim().parse::<u8>().unwrap_or(0) }
}

#[no_mangle]
pub extern "C-unwind" fn lin_parse_uint16(s: *const LinString) -> u16 {
    unsafe { (*s).as_str().trim().parse::<u16>().unwrap_or(0) }
}

#[no_mangle]
pub extern "C-unwind" fn lin_parse_uint32(s: *const LinString) -> u32 {
    unsafe {
        if let Some(v) = digits_of(s) {
            if v <= u32::MAX as u64 {
                return v as u32;
            }
        }
        (*s).as_str().trim().parse::<u32>().unwrap_or(0)
    }
}

#[no_mangle]
pub extern "C-unwind" fn lin_parse_uint64(s: *const LinString) -> u64 {
    unsafe {
        if let Some(v) = digits_of(s) {
            return v;
        }
        (*s).as_str().trim().parse::<u64>().unwrap_or(0)
    }
}

#[no_mangle]
pub extern "C-unwind" fn lin_parse_int64(s: *const LinString) -> i64 {
    unsafe {
        if let Some(v) = digits_of(s) {
            return v as i64;
        }
        (*s).as_str().trim().parse::<i64>().unwrap_or(0)
    }
}

#[no_mangle]
pub extern "C-unwind" fn lin_parse_float32(s: *const LinString) -> f32 {
    unsafe { (*s).as_str().trim().parse::<f32>().unwrap_or(0.0) }
}

#[no_mangle]
pub unsafe extern "C-unwind" fn lin_try_parse_uint8(s: *const LinString) -> *mut u8 {
    let st = (*s).as_str();
    match st.trim().parse::<u8>() {
        Ok(n) => crate::tagged::lin_box_int32(n as i32),
        Err(_) => std::ptr::null_mut(),
    }
}

#[no_mangle]
pub unsafe extern "C-unwind" fn lin_try_parse_uint16(s: *const LinString) -> *mut u8 {
    let st = (*s).as_str();
    match st.trim().parse::<u16>() {
        Ok(n) => crate::tagged::lin_box_int32(n as i32),
        Err(_) => std::ptr::null_mut(),
    }
}

#[no_mangle]
pub unsafe extern "C-unwind" fn lin_try_parse_uint32(s: *const LinString) -> *mut u8 {
    let st = (*s).as_str();
    match st.trim().parse::<u32>() {
        // UInt32 values that fit in i32 range use the int32 box; larger values use int64.
        Ok(n) => crate::tagged::lin_box_int64(n as i64),
        Err(_) => std::ptr::null_mut(),
    }
}

#[no_mangle]
pub unsafe extern "C-unwind" fn lin_try_parse_uint64(s: *const LinString) -> *mut u8 {
    let st = (*s).as_str();
    match st.trim().parse::<u64>() {
        Ok(n) => crate::tagged::lin_box_uint64(n),
        Err(_) => std::ptr::null_mut(),
    }
}

#[no_mangle]
pub unsafe extern "C-unwind" fn lin_try_parse_int64(s: *const LinString) -> *mut u8 {
    if let Some(v) = digits_of(s) {
        return crate::tagged::lin_box_int64(v as i64);
    }
    let st = (*s).as_str();
    match st.trim().parse::<i64>() {
        Ok(n) => crate::tagged::lin_box_int64(n),
        Err(_) => std::ptr::null_mut(),
    }
}

#[no_mangle]
pub unsafe extern "C-unwind" fn lin_try_parse_float32(s: *const LinString) -> *mut u8 {
    let st = (*s).as_str();
    match st.trim().parse::<f32>() {
        Ok(f) => crate::tagged::lin_box_float64(f as f64),
        Err(_) => std::ptr::null_mut(),
    }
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
