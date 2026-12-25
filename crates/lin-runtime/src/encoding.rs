//! The byte loops of `std/encoding`: base64 and percent coding, and hex decoding. Encoders take a
//! `UInt8[]` or a `String` and give a `String`; decoders of untrusted text give a `UInt8[]` box, or
//! the `Error` for the first thing wrong with it.

use crate::crypto::{make_byte_buf, read_byte_buf};
use crate::fs::make_error_tagged;
use crate::string::{LinString, lin_string_from_bytes};
use crate::tagged::{alloc_tagged, TAG_ARRAY};

const PAD: u8 = b'=';

unsafe fn text_bytes<'a>(s: *const LinString) -> &'a [u8] {
    (*s).as_str().as_bytes()
}

unsafe fn ascii_string(bytes: &[u8]) -> *mut LinString {
    lin_string_from_bytes(bytes.as_ptr(), bytes.len() as u32)
}

unsafe fn decoded(result: Result<Vec<u8>, &str>) -> *mut u8 {
    match result {
        Ok(bytes) => alloc_tagged(TAG_ARRAY, make_byte_buf(&bytes) as u64),
        Err(message) => make_error_tagged(message),
    }
}

fn base64(bytes: &[u8], alphabet: &[u8; 64], pad: bool) -> Vec<u8> {
    let mut out = Vec::with_capacity(bytes.len().div_ceil(3) * 4);
    for group in bytes.chunks(3) {
        let at = |i: usize| group.get(i).map_or(0, |&byte| u32::from(byte));
        let triple = at(0) << 16 | at(1) << 8 | at(2);
        // A group of n bytes is written as n + 1 characters.
        for i in 0..4 {
            if i <= group.len() {
                out.push(alphabet[(triple >> (18 - 6 * i) & 63) as usize]);
            } else if pad {
                out.push(PAD);
            }
        }
    }
    out
}

#[no_mangle]
pub unsafe extern "C-unwind" fn lin_encoding_base64(arr: *const u8) -> *mut LinString {
    const ALPHABET: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    ascii_string(&base64(&read_byte_buf(arr), ALPHABET, true))
}

#[no_mangle]
pub unsafe extern "C-unwind" fn lin_encoding_base64_url(arr: *const u8) -> *mut LinString {
    const ALPHABET: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789-_";
    ascii_string(&base64(&read_byte_buf(arr), ALPHABET, false))
}

/// Whitespace is skipped, `=` may only complete a group of two or three characters, and nothing but
/// whitespace and `=` may follow one.
fn base64_bytes(text: &[u8], url: bool) -> Result<Vec<u8>, &'static str> {
    let (plus, slash) = if url { (b'-', b'_') } else { (b'+', b'/') };
    let mut out = Vec::with_capacity(text.len() / 4 * 3 + 2);
    let (mut group, mut sextets, mut padded) = (0u32, 0, false);
    for &byte in text {
        let sextet = match byte {
            b' ' | b'\t' | b'\r' | b'\n' => continue,
            PAD => {
                if !padded && sextets != 2 && sextets != 3 {
                    return Err("base64: invalid padding");
                }
                padded = true;
                continue;
            }
            _ if padded => return Err("base64: data after padding"),
            b'A'..=b'Z' => byte - b'A',
            b'a'..=b'z' => byte - b'a' + 26,
            b'0'..=b'9' => byte - b'0' + 52,
            _ if byte == plus => 62,
            _ if byte == slash => 63,
            _ => return Err("base64: invalid character"),
        };
        group = group << 6 | u32::from(sextet);
        sextets += 1;
        if sextets == 4 {
            out.extend_from_slice(&[(group >> 16) as u8, (group >> 8) as u8, group as u8]);
            (group, sextets) = (0, 0);
        }
    }
    match sextets {
        1 => return Err("base64: invalid length"),
        2 => out.push((group >> 4) as u8),
        3 => out.extend_from_slice(&[(group >> 10) as u8, (group >> 2) as u8]),
        _ => {}
    }
    Ok(out)
}

#[no_mangle]
pub unsafe extern "C-unwind" fn lin_encoding_base64_decode(s: *const LinString, url: bool) -> *mut u8 {
    decoded(base64_bytes(text_bytes(s), url))
}

fn hex_digit(byte: u8) -> Option<u8> {
    (byte as char).to_digit(16).map(|digit| digit as u8)
}

/// The byte two hex digits spell.
fn hex_pair(high: u8, low: u8) -> Option<u8> {
    Some(hex_digit(high)? << 4 | hex_digit(low)?)
}

fn hex_bytes(text: &[u8]) -> Result<Vec<u8>, &'static str> {
    if text.len() % 2 != 0 {
        return Err("hex: odd-length input");
    }
    let mut out = Vec::with_capacity(text.len() / 2);
    for pair in text.chunks_exact(2) {
        out.push(hex_pair(pair[0], pair[1]).ok_or("hex: invalid character")?);
    }
    Ok(out)
}

#[no_mangle]
pub unsafe extern "C-unwind" fn lin_encoding_hex_decode(s: *const LinString) -> *mut u8 {
    decoded(hex_bytes(text_bytes(s)))
}

/// Percent-escape every byte but the unreserved ones; `plus_space` writes a space as `+`.
#[no_mangle]
pub unsafe extern "C-unwind" fn lin_encoding_percent(s: *const LinString, plus_space: bool) -> *mut LinString {
    const DIGITS: &[u8; 16] = b"0123456789ABCDEF";
    let text = text_bytes(s);
    let mut out = Vec::with_capacity(text.len());
    for &byte in text {
        match byte {
            b' ' if plus_space => out.push(b'+'),
            b'-' | b'.' | b'_' | b'~' => out.push(byte),
            _ if byte.is_ascii_alphanumeric() => out.push(byte),
            _ => out.extend_from_slice(&[b'%', DIGITS[usize::from(byte >> 4)], DIGITS[usize::from(byte & 15)]]),
        }
    }
    ascii_string(&out)
}

/// The bytes of percent-coded text, `+` being a space. A `%` that does not start an escape is an
/// error, or with `lenient` stands for itself.
fn percent_bytes(text: &[u8], lenient: bool) -> Result<Vec<u8>, &'static str> {
    let mut out = Vec::with_capacity(text.len());
    let mut at = 0;
    while at < text.len() {
        let byte = text[at];
        at += 1;
        out.push(match byte {
            b'+' => b' ',
            b'%' => {
                let escaped = match text.get(at..at + 2) {
                    Some(&[high, low]) => hex_pair(high, low).ok_or("url: invalid percent-escape"),
                    _ => Err("url: truncated percent-escape"),
                };
                match escaped {
                    Ok(escaped) => {
                        at += 2;
                        escaped
                    }
                    Err(_) if lenient => byte,
                    Err(message) => return Err(message),
                }
            }
            _ => byte,
        });
    }
    Ok(out)
}

#[no_mangle]
pub unsafe extern "C-unwind" fn lin_encoding_percent_decode(s: *const LinString) -> *mut u8 {
    decoded(percent_bytes(text_bytes(s), false))
}

/// A query component's bytes: as `percent_decode`, but keeping what is not an escape.
#[no_mangle]
pub unsafe extern "C-unwind" fn lin_encoding_query_decode(s: *const LinString) -> *mut u8 {
    make_byte_buf(&percent_bytes(text_bytes(s), true).unwrap_or_default())
}
