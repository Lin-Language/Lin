use crate::string::{LinString, lin_string_from_bytes};

// Constants — returned as f64
#[no_mangle] pub extern "C" fn lin_math_pi() -> f64 { std::f64::consts::PI }
#[no_mangle] pub extern "C" fn lin_math_e() -> f64 { std::f64::consts::E }
#[no_mangle] pub extern "C" fn lin_math_infinity() -> f64 { f64::INFINITY }
#[no_mangle] pub extern "C" fn lin_math_nan() -> f64 { f64::NAN }

// Math operations
#[no_mangle] pub extern "C" fn lin_math_floor(x: f64) -> f64 { x.floor() }
#[no_mangle] pub extern "C" fn lin_math_ceil(x: f64) -> f64 { x.ceil() }
#[no_mangle] pub extern "C" fn lin_math_round(x: f64) -> f64 { x.round() }
#[no_mangle] pub extern "C" fn lin_math_trunc(x: f64) -> f64 { x.trunc() }
#[no_mangle] pub extern "C" fn lin_math_sqrt(x: f64) -> f64 { x.sqrt() }
#[no_mangle] pub extern "C" fn lin_math_pow(base: f64, exp: f64) -> f64 { base.powf(exp) }
#[no_mangle] pub extern "C" fn lin_math_exp(x: f64) -> f64 { x.exp() }
#[no_mangle] pub extern "C" fn lin_math_log(x: f64) -> f64 { x.ln() }
#[no_mangle] pub extern "C" fn lin_math_log2(x: f64) -> f64 { x.log2() }
#[no_mangle] pub extern "C" fn lin_math_log10(x: f64) -> f64 { x.log10() }
#[no_mangle] pub extern "C" fn lin_math_sin(x: f64) -> f64 { x.sin() }
#[no_mangle] pub extern "C" fn lin_math_cos(x: f64) -> f64 { x.cos() }
#[no_mangle] pub extern "C" fn lin_math_tan(x: f64) -> f64 { x.tan() }
#[no_mangle] pub extern "C" fn lin_math_asin(x: f64) -> f64 { x.asin() }
#[no_mangle] pub extern "C" fn lin_math_acos(x: f64) -> f64 { x.acos() }
#[no_mangle] pub extern "C" fn lin_math_atan(x: f64) -> f64 { x.atan() }
#[no_mangle] pub extern "C" fn lin_math_atan2(y: f64, x: f64) -> f64 { y.atan2(x) }
#[no_mangle] pub extern "C" fn lin_math_abs_f64(x: f64) -> f64 { x.abs() }
#[no_mangle] pub extern "C" fn lin_math_abs_i64(x: i64) -> i64 { x.abs() }
#[no_mangle] pub extern "C" fn lin_math_min_f64(a: f64, b: f64) -> f64 { a.min(b) }
#[no_mangle] pub extern "C" fn lin_math_max_f64(a: f64, b: f64) -> f64 { a.max(b) }
#[no_mangle]
pub extern "C-unwind" fn lin_math_clamp(x: f64, lo: f64, hi: f64) -> f64 {
    // False for a NaN bound too.
    if !(lo <= hi) {
        clamp_fault(lo, hi);
    }
    x.clamp(lo, hi)
}

#[cold]
#[inline(never)]
fn clamp_fault(lo: f64, hi: f64) -> ! {
    crate::fault::runtime_fault(&format!(
        "Runtime error: clamp: lo must not be greater than hi and neither may be NaN (lo = {lo:?}, hi = {hi:?})"
    ))
}
#[no_mangle] pub extern "C" fn lin_math_sign(x: f64) -> i64 { if x < 0.0 { -1 } else if x > 0.0 { 1 } else { 0 } }
#[no_mangle] pub extern "C" fn lin_math_is_nan(x: f64) -> bool { x.is_nan() }
#[no_mangle] pub extern "C" fn lin_math_is_finite(x: f64) -> bool { x.is_finite() }
#[no_mangle] pub extern "C" fn lin_math_random() -> f64 {
    // Simple LCG random — not cryptographic
    use std::time::SystemTime;
    static SEED: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    let seed = SEED.load(std::sync::atomic::Ordering::Relaxed);
    let new_seed = if seed == 0 {
        SystemTime::now().duration_since(SystemTime::UNIX_EPOCH)
            .map(|d| d.as_nanos() as u64).unwrap_or(12345)
    } else {
        seed.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407)
    };
    SEED.store(new_seed, std::sync::atomic::Ordering::Relaxed);
    (new_seed >> 11) as f64 / (1u64 << 53) as f64
}

/// `x` with `decimals` places written into `buf`, rounding the exact binary value half to even as
/// `format!("{:.*}")` does; `None` outside the range this computes exactly.
#[inline]
fn fixed_digits(x: f64, decimals: usize, buf: &mut [u8; 48]) -> Option<usize> {
    if decimals > 20 || !(x.abs() < 18_446_744_073_709_551_616.0) {
        return None;
    }
    let bits = x.to_bits();
    let exponent = (bits >> 52) as i32 & 0x7ff;
    let fraction = bits & ((1 << 52) - 1);
    let (mantissa, shift) = if exponent == 0 { (fraction, 1074) } else { (fraction | 1 << 52, 1075 - exponent) };
    // `x * 10^decimals` rounded to an integer: the product is below 2^121, so it is exact.
    let scale = 10u128.pow(decimals as u32);
    let scaled: u128 = if shift <= 0 {
        ((mantissa as u128) << -shift).checked_mul(scale)?
    } else {
        let product = mantissa as u128 * scale;
        if shift >= 128 {
            0
        } else {
            let (whole, rest, half) = (product >> shift, product & ((1u128 << shift) - 1), 1u128 << (shift - 1));
            whole + (rest > half || (rest == half && whole & 1 == 1)) as u128
        }
    };
    let mut at = buf.len();
    let mut n = scaled;
    let mut written = 0;
    // 19 digits at a time come off in 64-bit arithmetic.
    loop {
        let (high, mut low) = if n > u64::MAX as u128 { (n / 10_000_000_000_000_000_000, (n % 10_000_000_000_000_000_000) as u64) } else { (0, n as u64) };
        let mut left = 19;
        while if high > 0 { left > 0 } else { low > 0 || written <= decimals } {
            if written == decimals && decimals > 0 {
                at -= 1;
                buf[at] = b'.';
            }
            at -= 1;
            buf[at] = b'0' + (low % 10) as u8;
            low /= 10;
            written += 1;
            left -= 1;
        }
        if high == 0 {
            break;
        }
        n = high;
    }
    if bits >> 63 != 0 {
        at -= 1;
        buf[at] = b'-';
    }
    let len = buf.len() - at;
    buf.copy_within(at.., 0);
    Some(len)
}

/// The most decimals `toFixed` takes: the most `format!` takes, and far past the 1074 places a
/// `Float64` can have.
const MAX_DECIMALS: i64 = u16::MAX as i64;

#[cold]
#[inline(never)]
fn decimals_fault(decimals: i64) -> ! {
    crate::fault::runtime_fault(&format!(
        "Runtime error: toFixed: decimals must be between 0 and {MAX_DECIMALS}, got {decimals}"
    ))
}

#[no_mangle]
pub unsafe extern "C-unwind" fn lin_math_to_fixed(x: f64, decimals: i64) -> *mut LinString {
    let mut buf = [0u8; 48];
    if let Some(len) = fixed_digits(x, decimals as usize, &mut buf) {
        return lin_string_from_bytes(buf.as_ptr(), len);
    }
    if !(0..=MAX_DECIMALS).contains(&decimals) {
        decimals_fault(decimals);
    }
    let s = format!("{:.prec$}", x, prec = decimals as usize);
    lin_string_from_bytes(s.as_ptr(), s.len())
}

#[cfg(test)]
mod fixed_digits_tests {
    use super::fixed_digits;

    fn check(x: f64, decimals: usize) {
        let mut buf = [0u8; 48];
        if let Some(len) = fixed_digits(x, decimals, &mut buf) {
            let got = std::str::from_utf8(&buf[..len]).unwrap();
            assert_eq!(got, format!("{:.*}", decimals, x), "bits={:#x} decimals={decimals}", x.to_bits());
        }
    }

    #[test]
    fn matches_the_general_formatter() {
        let edges = [
            0.0, 0.5, 1.5, 2.5, 0.125, 1.005, 2.675, 1e15, 1e19, 1.8446744073709550e19, 9007199254740992.0, 5e-324,
            f64::MIN_POSITIVE, 1e-300, 5e-21, 999.9999999999, 1e300, f64::INFINITY, f64::NAN,
        ];
        for edge in edges {
            for decimals in 0..=21 {
                for x in [edge, f64::from_bits(edge.to_bits() + 1), f64::from_bits(edge.to_bits().wrapping_sub(1))] {
                    check(x, decimals);
                    check(-x, decimals);
                }
            }
        }
        let mut state = 0x9e37_79b9_7f4a_7c15u64;
        let mut next = move || {
            state ^= state << 13;
            state ^= state >> 7;
            state ^= state << 17;
            state
        };
        for i in 0..200_000u32 {
            let r = next();
            let decimals = (next() % 21) as usize;
            let x = match i % 5 {
                0 => f64::from_bits(r),
                1 => (r % 2_000_000) as f64 / 1000.0 - 1000.0,
                2 => ((r % 4001) as i64 - 2000) as f64 / (1u64 << (next() % 24)) as f64,
                3 => ((r % 200_000) as f64 + 0.5) / 10f64.powi((next() % 8) as i32),
                _ => (r as f64 / u64::MAX as f64) * 10f64.powi((next() % 40) as i32 - 20),
            };
            check(x, decimals);
        }
        // Halves with up to 12 binary places.
        for k in 0..2_000i64 {
            for places in 1..=12 {
                check((2 * k + 1) as f64 / (1u64 << places) as f64, places - 1);
            }
        }
    }
}
