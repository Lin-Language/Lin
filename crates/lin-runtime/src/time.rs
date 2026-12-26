use std::time::{SystemTime, UNIX_EPOCH, Duration};
use crate::string::{LinString, lin_string_from_bytes, lin_string_release};
use crate::fs::{make_string, make_error_tagged, borrow_lin_str};
use crate::map::{lin_map_alloc, map_store};
use crate::tagged::{lin_box_int64, TaggedVal, TAG_INT32, TAG_MAP, alloc_tagged};

/// Current Unix timestamp in milliseconds.
#[no_mangle]
pub extern "C" fn lin_time_now() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as i64)
        .unwrap_or(0)
}

/// Block for n milliseconds.
#[no_mangle]
pub extern "C" fn lin_time_sleep(ms: i64) {
    std::thread::sleep(Duration::from_millis(ms as u64));
}

/// Block for n microseconds.
#[no_mangle]
pub extern "C" fn lin_time_sleep_micros(us: i64) {
    std::thread::sleep(Duration::from_micros(us as u64));
}

/// Return a monotonic timer value in milliseconds (for elapsed timing).
/// Uses the same clock as lin_time_now so subtraction gives elapsed ms.
#[no_mangle]
pub extern "C" fn lin_time_start_timer() -> i64 {
    lin_time_now()
}

/// Elapsed milliseconds since timer_start (which is also a ms timestamp).
#[no_mangle]
pub extern "C" fn lin_time_elapsed(timer_start: i64) -> i64 {
    lin_time_now().wrapping_sub(timer_start)
}

/// Format a Unix ms timestamp as ISO 8601 string: "YYYY-MM-DDTHH:MM:SS.mmmZ".
#[no_mangle]
pub unsafe extern "C" fn lin_time_to_iso(ms: i64) -> *mut LinString {
    let c = CivilDateTime::from_unix_secs(div_floor(ms, 1000));
    match canonical_iso(&c, rem_floor(ms, 1000)) {
        Some(text) => crate::string::lin_string_from_bytes(text.as_ptr(), text.len()),
        None => make_string(&to_iso(ms)),
    }
}

/// `YYYY-MM-DDTHH:MM:SS.mmmZ`, for a year that takes four digits.
fn canonical_iso(c: &CivilDateTime, millis: i64) -> Option<[u8; 24]> {
    if !(0..=9999).contains(&c.year) {
        return None;
    }
    let mut out = *b"0000-00-00T00:00:00.000Z";
    for (at, width, value) in
        [(0, 4, c.year), (5, 2, c.month), (8, 2, c.day), (11, 2, c.hour), (14, 2, c.min), (17, 2, c.sec), (20, 3, millis)]
    {
        let mut rest = value as u32;
        for digit in out[at..at + width].iter_mut().rev() {
            *digit += (rest % 10) as u8;
            rest /= 10;
        }
    }
    Some(out)
}

fn to_iso(ms: i64) -> String {
    let c = CivilDateTime::from_unix_secs(div_floor(ms, 1000));
    let mut out = String::with_capacity(24);
    push_padded(&mut out, c.year, 4, '0');
    for (sep, v, width) in [('-', c.month, 2), ('-', c.day, 2), ('T', c.hour, 2), (':', c.min, 2), (':', c.sec, 2), ('.', rem_floor(ms, 1000), 3)] {
        out.push(sep);
        push_padded(&mut out, v, width, '0');
    }
    out.push('Z');
    out
}

/// Append `v` in decimal, padded to `width` characters including the sign. Zeros go after the
/// sign and spaces before it, as `{:04}` and `{:2}` do.
fn push_padded(out: &mut String, v: i64, width: usize, fill: char) {
    let mut digits = [0u8; 20];
    let mut at = digits.len();
    let mut rest = v.unsigned_abs();
    loop {
        at -= 1;
        digits[at] = b'0' + (rest % 10) as u8;
        rest /= 10;
        if rest == 0 {
            break;
        }
    }
    let len = digits.len() - at + usize::from(v < 0);
    if v < 0 && fill == '0' {
        out.push('-');
    }
    for _ in len..width {
        out.push(fill);
    }
    if v < 0 && fill != '0' {
        out.push('-');
    }
    for &d in &digits[at..] {
        out.push(d as char);
    }
}

fn is_leap(year: i64) -> bool {
    (year % 4 == 0 && year % 100 != 0) || year % 400 == 0
}

// ---------------------------------------------------------------------------
// Civil date/time <-> Unix seconds (UTC). Uses Howard Hinnant's well-known
// days_from_civil / civil_from_days algorithms (proleptic Gregorian), which are
// branch-light and valid across the full i64 range — no external date crate.
// ---------------------------------------------------------------------------

#[derive(Clone, Copy)]
struct CivilDateTime {
    year: i64,
    month: i64, // 1..=12
    day: i64,   // 1..=31
    hour: i64,  // 0..=23
    min: i64,   // 0..=59
    sec: i64,   // 0..=59
}

/// Days since 1970-01-01 for a civil (y, m, d). `m` in 1..=12, `d` in 1..=31.
fn days_from_civil(y: i64, m: i64, d: i64) -> i64 {
    let y = if m <= 2 { y - 1 } else { y };
    let era = if y >= 0 { y } else { y - 399 } / 400;
    let yoe = y - era * 400; // [0, 399]
    let doy = (153 * (if m > 2 { m - 3 } else { m + 9 }) + 2) / 5 + d - 1; // [0, 365]
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy; // [0, 146096]
    era * 146097 + doe - 719468
}

/// Civil (y, m, d) from days since 1970-01-01.
fn civil_from_days(z: i64) -> (i64, i64, i64) {
    let z = z + 719468;
    let era = if z >= 0 { z } else { z - 146096 } / 146097;
    let doe = z - era * 146097; // [0, 146096]
    let yoe = (doe - doe / 1460 + doe / 36524 - doe / 146096) / 365; // [0, 399]
    let y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100); // [0, 365]
    let mp = (5 * doy + 2) / 153; // [0, 11]
    let d = doy - (153 * mp + 2) / 5 + 1; // [1, 31]
    let m = if mp < 10 { mp + 3 } else { mp - 9 }; // [1, 12]
    (if m <= 2 { y + 1 } else { y }, m, d)
}

/// Euclidean division/modulo (floor), so negative timestamps split correctly.
fn div_floor(a: i64, b: i64) -> i64 {
    let q = a / b;
    if (a % b != 0) && ((a < 0) != (b < 0)) { q - 1 } else { q }
}
fn rem_floor(a: i64, b: i64) -> i64 {
    let r = a % b;
    if r != 0 && ((r < 0) != (b < 0)) { r + b } else { r }
}

impl CivilDateTime {
    fn from_unix_secs(secs: i64) -> Self {
        let days = div_floor(secs, 86400);
        let mut rem = rem_floor(secs, 86400);
        let (year, month, day) = civil_from_days(days);
        let hour = rem / 3600;
        rem %= 3600;
        let min = rem / 60;
        let sec = rem % 60;
        CivilDateTime { year, month, day, hour, min, sec }
    }

    /// Unix seconds for this civil date/time (UTC). Caller has validated ranges.
    fn to_unix_secs(&self) -> i64 {
        days_from_civil(self.year, self.month, self.day) * 86400
            + self.hour * 3600
            + self.min * 60
            + self.sec
    }
}

const MONTH_DAYS: [i64; 12] = [31, 28, 31, 30, 31, 30, 31, 31, 30, 31, 30, 31];

fn days_in_month(year: i64, month: i64) -> i64 {
    if month == 2 && is_leap(year) { 29 } else { MONTH_DAYS[(month - 1) as usize] }
}

/// Days elapsed before the 1st of each month in a non-leap year, indexed by `month - 1`.
const DAYS_BEFORE_MONTH: [i64; 12] = [0, 31, 59, 90, 120, 151, 181, 212, 243, 273, 304, 334];

/// Ordinal day of the year, 1..=366 (Jan 1 = 1). A table lookup plus the leap-day
/// adjustment — equivalent to `days_from_civil(y, m, d) - days_from_civil(y, 1, 1) + 1`
/// but without the second civil conversion. `month` is assumed in 1..=12.
fn day_of_year(year: i64, month: i64, day: i64) -> i64 {
    let leap_day = if month > 2 && is_leap(year) { 1 } else { 0 };
    DAYS_BEFORE_MONTH[(month - 1) as usize] + day + leap_day
}

const WEEKDAY_ABBR: [&str; 7] = ["Sun", "Mon", "Tue", "Wed", "Thu", "Fri", "Sat"];
const WEEKDAY_FULL: [&str; 7] = [
    "Sunday", "Monday", "Tuesday", "Wednesday", "Thursday", "Friday", "Saturday",
];
const MONTH_ABBR: [&str; 12] = [
    "Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec",
];
const MONTH_FULL: [&str; 12] = [
    "January", "February", "March", "April", "May", "June", "July", "August", "September",
    "October", "November", "December",
];

/// 0 = Sunday .. 6 = Saturday, for days since the epoch (1970-01-01 was a Thursday = 4).
fn weekday_from_days(days: i64) -> i64 {
    rem_floor(days + 4, 7)
}

/// Expand a strftime-style `pattern` for civil time `c`. Supports the common
/// UTC-relevant specifiers; an unknown `%x` is emitted verbatim (including the `%`).
fn strftime(c: &CivilDateTime, pattern: &str) -> String {
    let days = days_from_civil(c.year, c.month, c.day);
    let wd = weekday_from_days(days) as usize;
    let mut out = String::with_capacity(pattern.len() + 16);
    let mut chars = pattern.chars().peekable();
    while let Some(ch) = chars.next() {
        if ch != '%' {
            out.push(ch);
            continue;
        }
        match chars.next() {
            Some('Y') => push_padded(&mut out, c.year, 4, '0'),
            Some('m') => push_padded(&mut out, c.month, 2, '0'),
            Some('d') => push_padded(&mut out, c.day, 2, '0'),
            Some('e') => push_padded(&mut out, c.day, 2, ' '),
            Some('H') => push_padded(&mut out, c.hour, 2, '0'),
            Some('M') => push_padded(&mut out, c.min, 2, '0'),
            Some('S') => push_padded(&mut out, c.sec, 2, '0'),
            Some('y') => push_padded(&mut out, rem_floor(c.year, 100), 2, '0'),
            Some('j') => push_padded(&mut out, day_of_year(c.year, c.month, c.day), 3, '0'),
            Some('I') => {
                let h12 = if c.hour % 12 == 0 { 12 } else { c.hour % 12 };
                push_padded(&mut out, h12, 2, '0');
            }
            Some('p') => out.push_str(if c.hour < 12 { "AM" } else { "PM" }),
            Some('a') => out.push_str(WEEKDAY_ABBR[wd]),
            Some('A') => out.push_str(WEEKDAY_FULL[wd]),
            Some('b') | Some('h') => out.push_str(MONTH_ABBR[(c.month - 1) as usize]),
            Some('B') => out.push_str(MONTH_FULL[(c.month - 1) as usize]),
            Some('%') => out.push('%'),
            Some(other) => {
                // Unknown specifier: emit verbatim so the output is debuggable.
                out.push('%');
                out.push(other);
            }
            None => out.push('%'),
        }
    }
    out
}

/// Parse `s` against a strftime-style `pattern`, accumulating fields into a
/// CivilDateTime. Returns Err(message) on any structural or range error.
/// Only numeric specifiers are accepted for parsing (textual month/day names are
/// not parsed back). Unspecified fields default to UTC midnight on 1970-01-01.
fn strptime(s: &str, pattern: &str) -> Result<CivilDateTime, String> {
    // Defaults: 1970-01-01T00:00:00.
    let mut year = 1970i64;
    let mut month = 1i64;
    let mut day = 1i64;
    let mut hour = 0i64;
    let mut min = 0i64;
    let mut sec = 0i64;

    let sb = s.as_bytes();
    let mut si = 0usize;
    let mut pchars = pattern.chars();

    // Read up to `max` ASCII digits starting at si; advance si; require >= 1 digit.
    let read_num = |sb: &[u8], si: &mut usize, max: usize, field: &str| -> Result<i64, String> {
        let start = *si;
        let mut v: i64 = 0;
        let mut count = 0;
        while *si < sb.len() && count < max && sb[*si].is_ascii_digit() {
            v = v * 10 + (sb[*si] - b'0') as i64;
            *si += 1;
            count += 1;
        }
        if *si == start {
            Err(format!("expected a number for {} at position {}", field, start))
        } else {
            Ok(v)
        }
    };

    while let Some(pc) = pchars.next() {
        if pc == '%' {
            let spec = pchars.next().ok_or_else(|| "trailing '%' in pattern".to_string())?;
            match spec {
                'Y' => year = read_num(sb, &mut si, 4, "year")?,
                'y' => {
                    let yy = read_num(sb, &mut si, 2, "year")?;
                    // POSIX: 00-68 => 2000-2068, 69-99 => 1969-1999.
                    year = if yy <= 68 { 2000 + yy } else { 1900 + yy };
                }
                'm' => month = read_num(sb, &mut si, 2, "month")?,
                'd' | 'e' => day = read_num(sb, &mut si, 2, "day")?,
                'H' => hour = read_num(sb, &mut si, 2, "hour")?,
                'M' => min = read_num(sb, &mut si, 2, "minute")?,
                'S' => sec = read_num(sb, &mut si, 2, "second")?,
                '%' => {
                    if si < sb.len() && sb[si] == b'%' { si += 1; }
                    else { return Err("expected '%'".to_string()); }
                }
                other => return Err(format!("unsupported parse specifier %{}", other)),
            }
        } else {
            // Literal char: match exactly (compare bytes; pattern literals are ASCII here).
            let mut buf = [0u8; 4];
            let enc = pc.encode_utf8(&mut buf).as_bytes();
            if si + enc.len() <= sb.len() && &sb[si..si + enc.len()] == enc {
                si += enc.len();
            } else {
                return Err(format!("expected '{}' at position {}", pc, si));
            }
        }
    }

    validate_civil(year, month, day, hour, min, sec)?;
    Ok(CivilDateTime { year, month, day, hour, min, sec })
}

fn validate_civil(year: i64, month: i64, day: i64, hour: i64, min: i64, sec: i64) -> Result<(), String> {
    if !(1..=12).contains(&month) {
        return Err(format!("month {} out of range 1..=12", month));
    }
    let dim = days_in_month(year, month);
    if day < 1 || day > dim {
        return Err(format!("day {} out of range 1..={} for {:04}-{:02}", day, dim, year, month));
    }
    if !(0..=23).contains(&hour) {
        return Err(format!("hour {} out of range 0..=23", hour));
    }
    if !(0..=59).contains(&min) {
        return Err(format!("minute {} out of range 0..=59", min));
    }
    if !(0..=59).contains(&sec) {
        return Err(format!("second {} out of range 0..=59", sec));
    }
    Ok(())
}

/// Parse an ISO 8601 date/datetime. Accepts:
///   - `YYYY-MM-DD`                                (UTC midnight)
///   - `YYYY-MM-DDThh:mm[:ss[.fff]]` with optional `Z` / `±hh:mm` / `±hhmm` offset
/// A space may replace `T`. Returns Unix milliseconds.
fn parse_iso(s: &str) -> Result<i64, String> {
    if let Some(ms) = parse_canonical_iso(s.as_bytes()) {
        return Ok(ms);
    }
    parse_any_iso(s)
}

/// `YYYY-MM-DDTHH:MM:SSZ`, with or without `.mmm`, naming a real instant. `None` for any other text,
/// which [`parse_any_iso`] reads or rejects.
fn parse_canonical_iso(s: &[u8]) -> Option<i64> {
    let millis = match s.len() {
        20 => 0,
        24 if s[19] == b'.' => digits(&s[20..23])?,
        _ => return None,
    };
    if [s[4], s[7], s[10], s[13], s[16], s[s.len() - 1]] != *b"--T::Z" {
        return None;
    }
    let (year, month, day) = (digits(&s[..4])?, digits(&s[5..7])?, digits(&s[8..10])?);
    let (hour, min, sec) = (digits(&s[11..13])?, digits(&s[14..16])?, digits(&s[17..19])?);
    let real = (1..=12).contains(&month)
        && (1..=days_in_month(year, month)).contains(&day)
        && hour < 24
        && min < 60
        && sec < 60;
    real.then(|| CivilDateTime { year, month, day, hour, min, sec }.to_unix_secs() * 1000 + millis)
}

#[inline]
fn digits(s: &[u8]) -> Option<i64> {
    s.iter().try_fold(0, |n, &d| d.is_ascii_digit().then(|| n * 10 + i64::from(d - b'0')))
}

fn parse_any_iso(s: &str) -> Result<i64, String> {
    let s = s.trim();
    let bytes = s.as_bytes();
    let err = || format!("invalid ISO 8601 datetime: {:?}", s);

    // Date part: YYYY-MM-DD (exactly 10 chars).
    if bytes.len() < 10 {
        return Err(err());
    }
    let date = s.get(..10).ok_or_else(err)?;
    let mut dparts = date.split('-');
    let (year, month, day) = match (dparts.next(), dparts.next(), dparts.next(), dparts.next()) {
        (Some(y), Some(m), Some(d), None) if y.len() == 4 && m.len() == 2 && d.len() == 2 => (y, m, d),
        _ => return Err(err()),
    };
    let year: i64 = year.parse().map_err(|_| err())?;
    let month: i64 = month.parse().map_err(|_| err())?;
    let day: i64 = day.parse().map_err(|_| err())?;

    let mut hour = 0i64;
    let mut min = 0i64;
    let mut sec = 0i64;
    let mut millis = 0i64;
    let mut offset_secs = 0i64; // east-positive; subtract to get UTC

    if bytes.len() > 10 {
        let sep = bytes[10];
        if sep != b'T' && sep != b' ' {
            return Err(err());
        }
        let mut rest = &s[11..];

        // Trailing timezone: 'Z', or ±hh:mm / ±hhmm at the end.
        if let Some(stripped) = rest.strip_suffix('Z').or_else(|| rest.strip_suffix('z')) {
            rest = stripped;
        } else if let Some(pos) = rest.rfind(['+', '-']) {
            // Guard: only treat as offset if it looks like one (not part of time).
            let sign = if rest.as_bytes()[pos] == b'+' { 1 } else { -1 };
            let off = &rest[pos + 1..];
            let (oh, om) = if let Some((h, m)) = off.split_once(':') {
                (h, m)
            } else if off.len() == 4 {
                (off.get(..2).ok_or_else(err)?, off.get(2..).ok_or_else(err)?)
            } else if off.len() == 2 {
                (off, "0")
            } else {
                return Err(err());
            };
            let oh: i64 = oh.parse().map_err(|_| err())?;
            let om: i64 = om.parse().map_err(|_| err())?;
            offset_secs = sign * (oh * 3600 + om * 60);
            rest = &rest[..pos];
        }

        // Time: hh:mm[:ss[.fff]]
        let (clock, frac) = match rest.split_once('.') {
            Some((c, f)) => (c, Some(f)),
            None => (rest, None),
        };
        let mut tparts = clock.split(':');
        let (h, m, s) = match (tparts.next(), tparts.next(), tparts.next(), tparts.next()) {
            (Some(h), Some(m), s, None) => (h, m, s),
            _ => return Err(err()),
        };
        hour = h.parse().map_err(|_| err())?;
        min = m.parse().map_err(|_| err())?;
        if let Some(s) = s {
            sec = s.parse().map_err(|_| err())?;
        }
        if let Some(f) = frac {
            // Use the first three fractional digits as milliseconds.
            let mut digits = f.chars();
            for place in [100, 10, 1] {
                let Some(ch) = digits.next() else { break };
                millis += i64::from(ch.to_digit(10).ok_or_else(err)?) * place;
            }
        }
    }

    validate_civil(year, month, day, hour, min, sec).map_err(|_| err())?;
    let c = CivilDateTime { year, month, day, hour, min, sec };
    Ok((c.to_unix_secs() - offset_secs) * 1000 + millis)
}

// ---------------------------------------------------------------------------
// FFI entry points: format / fromIso / parse
// ---------------------------------------------------------------------------

/// format: (ts_ms: Int64, pattern: String) => String. Strftime-style, UTC.
#[no_mangle]
pub unsafe extern "C-unwind" fn lin_time_format(ms: i64, pattern: *const u8) -> *mut LinString {
    let pat = borrow_lin_str(pattern).unwrap_or_default();
    let c = CivilDateTime::from_unix_secs(div_floor(ms, 1000));
    let s = strftime(&c, pat);
    make_string(&s)
}

/// fromIso: (s: String) => Int64 | Error. Unix milliseconds, or an Error object.
#[no_mangle]
pub unsafe extern "C-unwind" fn lin_pair_time_from_iso(s: *const u8) -> crate::pair::Tagged {
    crate::pair::Tagged::from_box(time_from_iso_boxed(s), crate::tagged::TAG_INT64)
}

unsafe fn time_from_iso_boxed(s: *const u8) -> *mut u8 {
    let input = match borrow_lin_str(s) {
        Some(v) => v,
        None => return make_error_tagged("fromIso: invalid string"),
    };
    match parse_iso(input) {
        Ok(ms) => lin_box_int64(ms),
        Err(e) => make_error_tagged(&e),
    }
}

/// parse: (s: String, pattern: String) => Int64 | Error. Unix milliseconds (UTC).
#[no_mangle]
pub unsafe extern "C-unwind" fn lin_pair_time_parse(s: *const u8, pattern: *const u8) -> crate::pair::Tagged {
    crate::pair::Tagged::from_box(time_parse_boxed(s, pattern), crate::tagged::TAG_INT64)
}

unsafe fn time_parse_boxed(s: *const u8, pattern: *const u8) -> *mut u8 {
    let input = match borrow_lin_str(s) {
        Some(v) => v,
        None => return make_error_tagged("parse: invalid string"),
    };
    let pat = match borrow_lin_str(pattern) {
        Some(v) => v,
        None => return make_error_tagged("parse: invalid pattern"),
    };
    match strptime(input, pat) {
        Ok(c) => lin_box_int64(c.to_unix_secs() * 1000),
        Err(e) => make_error_tagged(&format!("parse '{}' with '{}': {}", input, pat, e)),
    }
}

// ---------------------------------------------------------------------------
// Civil-date FFI: components / from_components (pure, UTC).
// ---------------------------------------------------------------------------

/// Set an Int32 field (key -> value) on an object, balancing the key reference.
unsafe fn map_set_int32(map: *mut crate::map::LinMap, key: &str, val: i32) {
    let k = make_string(key);
    let mut tv: TaggedVal = std::mem::zeroed();
    tv.tag = TAG_INT32;
    tv.payload = val as i64 as u64;
    map_store(map, k, &tv);
    lin_string_release(k);
}

/// components: (ts_ms: Int64) => AnyVal. Decompose a Unix-millisecond instant into UTC calendar
/// fields. Never fails: every Int64 is a valid instant. Uses floor division so negative
/// (pre-1970) timestamps decompose correctly. month 1-12, day 1-31, hour 0-23,
/// minute/second 0-59, millis 0-999, weekday 0=Sunday..6=Saturday, yearDay 1-366.
#[no_mangle]
pub unsafe extern "C" fn lin_time_components(ms: i64) -> *mut u8 {
    let days = div_floor(ms, 86_400_000);
    let mut rem = rem_floor(ms, 86_400_000); // [0, 86_400_000)
    let (year, month, day) = civil_from_days(days);
    let millis = rem % 1000;
    rem /= 1000; // seconds within the day [0, 86400)
    let hour = rem / 3600;
    rem %= 3600;
    let minute = rem / 60;
    let second = rem % 60;
    let weekday = weekday_from_days(days);
    let year_day = day_of_year(year, month, day);

    let map = lin_map_alloc(9, 0);
    map_set_int32(map, "year", year as i32);
    map_set_int32(map, "month", month as i32);
    map_set_int32(map, "day", day as i32);
    map_set_int32(map, "hour", hour as i32);
    map_set_int32(map, "minute", minute as i32);
    map_set_int32(map, "second", second as i32);
    map_set_int32(map, "millis", millis as i32);
    map_set_int32(map, "weekday", weekday as i32);
    map_set_int32(map, "yearDay", year_day as i32);
    alloc_tagged(TAG_MAP, map as u64)
}

/// from_components: (year, month, day, hour, minute, second, millis: Int32)
///   => Int64 (boxed) | Error. Inverse of `components`. Validates every field
/// (rejecting rather than normalising) against leap-year-aware month lengths so
/// calendar typos surface as errors. This is the single source of range-validation
/// truth shared by `fromComponents` (and the pre-clamped `addMonths` path, which
/// by construction cannot trip it).
#[no_mangle]
pub unsafe extern "C" fn lin_time_from_components(
    year: i64,
    month: i64,
    day: i64,
    hour: i64,
    minute: i64,
    second: i64,
    millis: i64,
) -> *mut u8 {
    let (y, mo, d) = (year, month, day);
    let (h, mi, s, ml) = (hour, minute, second, millis);

    if !(1..=12).contains(&mo) {
        return make_error_tagged(&format!("month {} out of range", month));
    }
    let dim = days_in_month(y, mo);
    if d < 1 || d > dim {
        return make_error_tagged(&format!(
            "day {} out of range for month {} of {}",
            day, month, year
        ));
    }
    if !(0..=23).contains(&h) {
        return make_error_tagged(&format!("hour {} out of range", hour));
    }
    if !(0..=59).contains(&mi) {
        return make_error_tagged(&format!("minute {} out of range", minute));
    }
    if !(0..=59).contains(&s) {
        return make_error_tagged(&format!("second {} out of range", second));
    }
    if !(0..=999).contains(&ml) {
        return make_error_tagged(&format!("millis {} out of range", millis));
    }

    let day_index = days_from_civil(y, mo, d);
    let ts = day_index * 86_400_000 + h * 3_600_000 + mi * 60_000 + s * 1000 + ml;
    lin_box_int64(ts)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn civil_roundtrip_epoch() {
        assert_eq!(days_from_civil(1970, 1, 1), 0);
        assert_eq!(civil_from_days(0), (1970, 1, 1));
    }

    #[test]
    fn known_iso_timestamps() {
        // 2024-01-15T10:30:00Z == 1705314600000 (verified against `date -u`).
        assert_eq!(parse_iso("2024-01-15T10:30:00Z").unwrap(), 1_705_314_600_000);
        // bare date == UTC midnight 1705276800000.
        assert_eq!(parse_iso("2024-01-15").unwrap(), 1_705_276_800_000);
        // fractional seconds → milliseconds.
        assert_eq!(parse_iso("2024-01-15T10:30:00.250Z").unwrap(), 1_705_314_600_250);
    }

    #[test]
    fn iso_offset_is_respected() {
        // 10:30+01:00 is 09:30Z.
        assert_eq!(
            parse_iso("2024-01-15T10:30:00+01:00").unwrap(),
            parse_iso("2024-01-15T09:30:00Z").unwrap()
        );
    }

    #[test]
    fn iso_rejects_garbage() {
        assert!(parse_iso("not a date").is_err());
        assert!(parse_iso("2024-13-01").is_err()); // month out of range
        assert!(parse_iso("2024-02-30").is_err()); // day out of range
    }

    #[test]
    fn strptime_examples() {
        assert_eq!(strptime("2024-01-15", "%Y-%m-%d").unwrap().to_unix_secs() * 1000, 1_705_276_800_000);
        assert_eq!(
            strptime("15/01/2024 10:30", "%d/%m/%Y %H:%M").unwrap().to_unix_secs() * 1000,
            1_705_314_600_000
        );
        assert!(strptime("bad", "%Y-%m-%d").is_err());
        // literal mismatch and out-of-range fields are errors.
        assert!(strptime("2024-13-01", "%Y-%m-%d").is_err());
    }

    #[test]
    fn strftime_examples() {
        // 1705314600 s == 2024-01-15T10:30:00Z.
        let c = CivilDateTime::from_unix_secs(1_705_314_600);
        assert_eq!(strftime(&c, "%Y-%m-%d"), "2024-01-15");
        assert_eq!(strftime(&c, "%H:%M:%S"), "10:30:00");
        assert_eq!(strftime(&c, "%Y-%m-%dT%H:%M:%S"), "2024-01-15T10:30:00");
        // 2024-01-15 was a Monday.
        assert_eq!(strftime(&c, "%a"), "Mon");
        assert_eq!(strftime(&c, "%B"), "January");
        // literal '%' and unknown specifier emitted verbatim.
        assert_eq!(strftime(&c, "%H%%"), "10%");
    }

    // Pure civil-date round-trip: from_components(components(ts)) == ts, over the
    // awkward corpus (epoch, pre-1970 negatives, leap-year Feb 29, year boundaries).
    // Exercises the same math the FFI intrinsics use without the box ABI.
    fn comps(ms: i64) -> (i64, i64, i64, i64, i64, i64, i64) {
        let days = div_floor(ms, 86_400_000);
        let mut rem = rem_floor(ms, 86_400_000);
        let (y, mo, d) = civil_from_days(days);
        let millis = rem % 1000;
        rem /= 1000;
        let h = rem / 3600;
        rem %= 3600;
        (y, mo, d, h, rem / 60, rem % 60, millis)
    }
    fn from_comps(c: (i64, i64, i64, i64, i64, i64, i64)) -> i64 {
        days_from_civil(c.0, c.1, c.2) * 86_400_000
            + c.3 * 3_600_000 + c.4 * 60_000 + c.5 * 1000 + c.6
    }

    #[test]
    fn civil_components_roundtrip_corpus() {
        let corpus: &[i64] = &[
            0,                  // epoch
            1_705_314_600_000,  // 2024-01-15T10:30:00Z
            -1,                 // 1969-12-31T23:59:59.999Z
            -86_400_000,        // 1969-12-31T00:00:00Z
            -100_000_000_000,   // deep pre-1970
            1_709_164_800_000,  // 2024-02-29T00:00:00Z (leap)
            1_709_251_199_999,  // 2024-02-29T23:59:59.999Z
            951_782_400_000,    // 2000-02-29 (leap, %400)
            -62_135_596_800_000,// 0001-01-01 area
            253_402_300_799_000,// year 9999 area
            1_704_067_199_999,  // 2023-12-31T23:59:59.999Z (year boundary)
            1_704_067_200_000,  // 2024-01-01T00:00:00Z
        ];
        for &ts in corpus {
            assert_eq!(from_comps(comps(ts)), ts, "roundtrip failed for ts={}", ts);
        }
    }

    #[test]
    fn components_known_values() {
        // 2024-01-15T10:30:00Z
        let c = comps(1_705_314_600_000);
        assert_eq!(c, (2024, 1, 15, 10, 30, 0, 0));
        // epoch weekday is Thursday=4 (Sunday-origin)
        assert_eq!(weekday_from_days(0), 4);
        // 2024-01-15 was a Monday=1
        assert_eq!(weekday_from_days(div_floor(1_705_314_600_000, 86_400_000)), 1);
    }

    #[test]
    fn day_of_year_matches_epoch_day_difference() {
        // The table-driven helper must agree with the `days - days_from_civil(y, 1, 1) + 1`
        // formula it replaced, for every calendar day of each year below: leap years, the
        // century non-leap / %400 leap pair, ordinary years, and pre-epoch years (negative
        // epoch days).
        let years: &[i64] = &[1600, 1899, 1900, 1901, 1969, 1970, 1999, 2000, 2020, 2021, 2024, 2100];
        for &y in years {
            let jan1 = days_from_civil(y, 1, 1);
            let mut expected_ordinal = 0i64;
            for m in 1..=12 {
                for d in 1..=days_in_month(y, m) {
                    expected_ordinal += 1;
                    let reference = days_from_civil(y, m, d) - jan1 + 1;
                    assert_eq!(
                        day_of_year(y, m, d),
                        reference,
                        "day_of_year mismatch for {y}-{m:02}-{d:02}"
                    );
                    // ...and it really is the running ordinal within the year.
                    assert_eq!(day_of_year(y, m, d), expected_ordinal);
                }
            }
            assert_eq!(expected_ordinal, if is_leap(y) { 366 } else { 365 });
        }
    }

    #[test]
    fn components_year_day_agrees_with_strftime_j() {
        // `%j` and the `yearDay` field of `components` share the helper; spot-check both
        // against known values, including a leap-day and a pre-epoch instant.
        let c = CivilDateTime::from_unix_secs(1_709_164_800); // 2024-02-29
        assert_eq!(strftime(&c, "%j"), "060");
        let c = CivilDateTime::from_unix_secs(-86_400); // 1969-12-31
        assert_eq!(strftime(&c, "%j"), "365");
        let c = CivilDateTime::from_unix_secs(1_704_067_200); // 2024-01-01
        assert_eq!(strftime(&c, "%j"), "001");
    }

    #[test]
    fn format_roundtrips_with_to_iso_date() {
        // format's date portion agrees with the existing to_iso path.
        let c = CivilDateTime::from_unix_secs(1_705_314_600);
        assert!(to_iso(1_705_314_600_000).starts_with(&strftime(&c, "%Y-%m-%dT%H:%M:%S")));
    }

    #[test]
    fn canonical_iso_reads_and_writes_as_the_general_forms_do() {
        for ms in [0, -1, 1_710_498_600_000, 253_402_300_799_999, -62_167_219_200_000, 951_782_399_007] {
            let c = CivilDateTime::from_unix_secs(div_floor(ms, 1000));
            let fast = canonical_iso(&c, rem_floor(ms, 1000)).expect("four-digit year");
            let text = std::str::from_utf8(&fast).unwrap();
            assert_eq!(text, to_iso(ms));
            assert_eq!(parse_canonical_iso(&fast), Some(ms));
            assert_eq!(parse_any_iso(text), Ok(ms));
        }
        assert!(canonical_iso(&CivilDateTime::from_unix_secs(253_402_300_800), 0).is_none());
        for text in [
            "2024-03-15T10:30:00Z", "2024-02-29T00:00:00Z", "2023-02-29T00:00:00Z", "2024-13-01T00:00:00Z",
            "2024-00-01T00:00:00Z", "2024-01-00T00:00:00Z", "2024-01-01T24:00:00Z", "2024-01-01T00:60:00Z",
            "2024-01-01T00:00:60Z", "2024-01-01 00:00:00Z", "+024-01-01T00:00:00Z", "2024-01-01T0a:00:00Z",
            "2024-01-01T00:00:00.12aZ", "2024-01-01T00:00:00+01Z", " 2024-01-01T00:00:00 ",
        ] {
            if let Some(ms) = parse_canonical_iso(text.as_bytes()) {
                assert_eq!(parse_any_iso(text), Ok(ms), "{text}");
            }
            assert_eq!(parse_iso(text), parse_any_iso(text), "{text}");
        }
    }

    #[test]
    fn every_one_or_two_character_change_to_a_canonical_time_reads_as_the_general_parser_does() {
        let bases = [
            "2024-03-15T10:30:00Z", "2024-02-29T23:59:59Z", "2023-12-31T00:00:00.999Z",
            "0000-01-01T00:00:00Z", "9999-12-31T23:59:59.000Z",
        ];
        let few = ['0', '1', '2', '3', '6', '9', '-', ':', '.', '+', 'T', 't', 'Z', 'z', ' ', 'a', '\n', 'é'];
        let check = |text: &str| assert_eq!(parse_iso(text), parse_any_iso(text), "{text:?}");
        for base in bases {
            let chars: Vec<char> = base.chars().collect();
            let with = |edits: &[(usize, char)]| {
                let mut out = chars.clone();
                edits.iter().for_each(|&(at, c)| out[at] = c);
                out.into_iter().collect::<String>()
            };
            for at in 0..chars.len() {
                for c in (0..128u8).map(char::from).chain(['é', '\u{a0}', '٣']) {
                    check(&with(&[(at, c)]));
                }
                check(&with(&[])[..at]);
                for c in few {
                    let mut longer = chars.clone();
                    longer.insert(at, c);
                    check(&longer.iter().collect::<String>());
                    for other in at + 1..chars.len() {
                        for d in few {
                            check(&with(&[(at, c), (other, d)]));
                        }
                    }
                }
            }
        }
    }
}
