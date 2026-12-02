//! `fromJson` generic type-directed decoder (ADR-031).
//!
//! `lin_from_json(value, descriptor)` validates a Json value (`TaggedVal*`) against a
//! compile-time schema descriptor emitted by codegen (see
//! `crates/lin-codegen/src/codegen/intrinsics.rs` `DescEncoder`). On success it returns an
//! independently-owned clone of the input value (zero structural copy — the inner heap payload
//! is retained, the box is fresh). On the FIRST structural mismatch it returns a fresh decode
//! `Error` object carrying a JSONPath-ish location.
//!
//! The descriptor is a flat little-endian byte blob; offsets are absolute byte indices into the
//! same blob, so recursive/cyclic types are finite back-edges. The byte format MUST match the
//! encoder. See the `KIND_*` constants below.

use std::fmt::Write as _;

use crate::array::{lin_array_length, LinArray};
use crate::fs::make_decode_error;
use crate::tagged::{
    TaggedVal, tagged_as_f64, lin_unbox_ptr, lin_tagged_clone,
    TAG_NULL, TAG_BOOL, TAG_INT8, TAG_INT16, TAG_INT32, TAG_INT64,
    TAG_UINT8, TAG_UINT16, TAG_UINT32, TAG_UINT64, TAG_FLOAT32, TAG_FLOAT64,
    TAG_STR, TAG_ARRAY, TAG_RECORD, TAG_MAP, TAG_SUMNODE,
    alloc_tagged,
};
use crate::map::{LinMap, KEY_KIND_STRING};

// Descriptor opcodes — keep in sync with DescEncoder in lin-codegen.
const KIND_JSON: u8 = 0;
const KIND_NULL: u8 = 1;
const KIND_BOOL: u8 = 2;
const KIND_STRING: u8 = 3;
const KIND_INT: u8 = 4;
const KIND_FLOAT: u8 = 5;
const KIND_ARRAY: u8 = 6;
const KIND_FIXED: u8 = 7;
const KIND_OBJECT: u8 = 8;
const KIND_UNION: u8 = 9;
const KIND_STRLIT: u8 = 10;
const KIND_MAP: u8 = 11;

/// Read-only cursor over the descriptor blob. The blob is a static const global (never freed).
struct Desc {
    base: *const u8,
}

impl Desc {
    #[inline]
    unsafe fn u8_at(&self, off: usize) -> u8 {
        *self.base.add(off)
    }
    #[inline]
    unsafe fn u16_at(&self, off: usize) -> u16 {
        let p = self.base.add(off);
        u16::from_le_bytes([*p, *p.add(1)])
    }
    #[inline]
    unsafe fn u32_at(&self, off: usize) -> u32 {
        let p = self.base.add(off);
        u32::from_le_bytes([*p, *p.add(1), *p.add(2), *p.add(3)])
    }
    #[inline]
    unsafe fn str_at(&self, off: usize, len: usize) -> &str {
        let slice = std::slice::from_raw_parts(self.base.add(off), len);
        std::str::from_utf8_unchecked(slice)
    }
}

/// `(tag, payload)` of a (possibly null) boxed Json value.
unsafe fn tag_payload(v: *const u8) -> (u8, u64) {
    if v.is_null() {
        return (TAG_NULL, 0);
    }
    let tv = &*(v as *const TaggedVal);
    (tv.tag, tv.payload)
}

/// True if `tag` is any numeric tag.
fn is_numeric_tag(tag: u8) -> bool {
    matches!(
        tag,
        TAG_INT8 | TAG_INT16 | TAG_INT32 | TAG_INT64
            | TAG_UINT8 | TAG_UINT16 | TAG_UINT32 | TAG_UINT64
            | TAG_FLOAT32 | TAG_FLOAT64
    )
}

/// Inclusive integer range for a target int of `width_bytes` bytes and signedness.
fn int_range(width_bytes: u8, signed: bool) -> (i128, i128) {
    let bits = (width_bytes as u32) * 8;
    if signed {
        let lo = -(1i128 << (bits - 1));
        let hi = (1i128 << (bits - 1)) - 1;
        (lo, hi)
    } else {
        (0, (1i128 << bits) - 1)
    }
}

/// Validate `value` against the descriptor node at byte offset `node`. Returns `Ok(())` on
/// match, or `Err(message)` on the first mismatch. `path` is the JSONPath-ish location of
/// `value`, built up as we descend; it is restored to its original length before returning so a
/// caller can reuse the same buffer across sibling fields/elements.
unsafe fn validate(
    value: *const u8,
    desc: &Desc,
    node: usize,
    path: &mut String,
) -> Result<(), String> {
    let kind = desc.u8_at(node);
    let (tag, payload) = tag_payload(value);

    match kind {
        KIND_JSON => Ok(()),
        KIND_NULL => {
            if tag == TAG_NULL {
                Ok(())
            } else {
                Err(format!("expected Null at {}", path))
            }
        }
        KIND_BOOL => {
            if tag == TAG_BOOL {
                Ok(())
            } else {
                Err(format!("expected Boolean at {}", path))
            }
        }
        KIND_STRING => {
            if tag == TAG_STR {
                Ok(())
            } else {
                Err(format!("expected String at {}", path))
            }
        }
        KIND_STRLIT => {
            // Node layout: KIND_STRLIT, u16 lit_len, lit_bytes.
            let lit_len = desc.u16_at(node + 1) as usize;
            let expected = desc.str_at(node + 3, lit_len);
            if tag != TAG_STR {
                return Err(format!("expected \"{}\" at {}", expected, path));
            }
            let s = &*(payload as *const crate::string::LinString);
            if s.as_str() == expected {
                Ok(())
            } else {
                Err(format!("expected \"{}\" at {}, got \"{}\"", expected, path, s.as_str()))
            }
        }
        KIND_INT => {
            let width = desc.u8_at(node + 1);
            let signed = desc.u8_at(node + 2) != 0;
            if !is_numeric_tag(tag) {
                return Err(format!("expected an integer at {}", path));
            }
            // A float-tagged number must be integral to satisfy an integer target.
            let as_int: i128 = match tag {
                TAG_FLOAT32 | TAG_FLOAT64 => {
                    let f = tagged_as_f64(tag, payload);
                    if f.fract() != 0.0 || !f.is_finite() {
                        return Err(format!("expected an integer at {}, got a non-integral number", path));
                    }
                    f as i128
                }
                TAG_UINT64 => payload as u128 as i128,
                _ => tagged_as_f64(tag, payload) as i128,
            };
            let (lo, hi) = int_range(width, signed);
            if as_int < lo || as_int > hi {
                Err(format!("integer at {} is out of range for the target type", path))
            } else {
                Ok(())
            }
        }
        KIND_FLOAT => {
            // Any number satisfies a float target.
            if is_numeric_tag(tag) {
                Ok(())
            } else {
                Err(format!("expected a number at {}", path))
            }
        }
        KIND_ARRAY => {
            if tag != TAG_ARRAY {
                return Err(format!("expected an array at {}", path));
            }
            let elem_off = desc.u32_at(node + 1) as usize;
            let arr = lin_unbox_ptr(value) as *const LinArray;
            let len = if arr.is_null() { 0 } else { lin_array_length(arr) };
            for i in 0..len {
                let elem = crate::array::lin_array_get_tagged(arr, i);
                let base_len = path.len();
                // Append the index directly into `path` (no throwaway String — this is the hot
                // success path); the formatted location is only ever read on error.
                let _ = write!(path, "[{}]", i);
                let r = validate(elem as *const u8, desc, elem_off, path);
                // lin_array_get_tagged allocates a fresh box we own; free it.
                crate::tagged::lin_tagged_release(elem as *mut u8);
                // On error, leave `path` at the failure site for the reported location.
                r?;
                path.truncate(base_len);
            }
            Ok(())
        }
        KIND_FIXED => {
            if tag != TAG_ARRAY {
                return Err(format!("expected a fixed-length array at {}", path));
            }
            let count = desc.u32_at(node + 1) as usize;
            let arr = lin_unbox_ptr(value) as *const LinArray;
            let len = if arr.is_null() { 0 } else { lin_array_length(arr) } as usize;
            if len != count {
                return Err(format!("expected an array of length {} at {}, got length {}", count, path, len));
            }
            for i in 0..count {
                let off = desc.u32_at(node + 5 + i * 4) as usize;
                let elem = crate::array::lin_array_get_tagged(arr, i as i64);
                let base_len = path.len();
                let _ = write!(path, "[{}]", i);
                let r = validate(elem as *const u8, desc, off, path);
                crate::tagged::lin_tagged_release(elem as *mut u8);
                r?;
                path.truncate(base_len);
            }
            Ok(())
        }
        KIND_OBJECT => {
            // Accept TAG_RECORD (sealed struct, Stage 6a) and TAG_MAP (map-backed structural types).
            // Field lookup goes through lin_map_get_bytes for TAG_MAP (no temp LinString alloc).
            if tag == TAG_MAP {
                let map = (*(value as *const TaggedVal)).payload as *const crate::map::LinMap;
                let nfields = desc.u32_at(node + 1) as usize;
                let mut cur = node + 5;
                return (|| -> Result<(), String> {
                    for _ in 0..nfields {
                        let klen = desc.u16_at(cur) as usize;
                        let key = desc.str_at(cur + 2, klen);
                        let nullable = desc.u8_at(cur + 2 + klen) != 0;
                        let val_off = desc.u32_at(cur + 2 + klen + 1) as usize;
                        cur += 2 + klen + 1 + 4;
                        let field = if map.is_null() {
                            std::ptr::null()
                        } else {
                            crate::map::lin_map_get_bytes(map, key.as_ptr(), key.len() as u32)
                        };
                        let field_present = !field.is_null() && (*field).tag != TAG_NULL;
                        if !field_present {
                            if nullable { continue; }
                            return Err(format!("missing required field \"{}\" at {}", key, path));
                        }
                        let base_len = path.len();
                        path.push('.');
                        path.push_str(key);
                        let r = validate(field as *const u8, desc, val_off, path);
                        if r.is_ok() { path.truncate(base_len); }
                        r?;
                    }
                    Ok(())
                })();
            }
            // TAG_RECORD: walk schema fields via lin_record_get_field (descriptor-walk, no LinMap).
            if tag == TAG_RECORD {
                let sealed = (*(value as *const TaggedVal)).payload as *const u8;
                if sealed.is_null() {
                    return Err(format!("expected an object at {}", path));
                }
                let nfields = desc.u32_at(node + 1) as usize;
                let mut cur = node + 5;
                return (|| -> Result<(), String> {
                    for _ in 0..nfields {
                        let klen = desc.u16_at(cur) as usize;
                        let key = desc.str_at(cur + 2, klen);
                        let nullable = desc.u8_at(cur + 2 + klen) != 0;
                        let val_off = desc.u32_at(cur + 2 + klen + 1) as usize;
                        cur += 2 + klen + 1 + 4;
                        // lin_record_get_field returns OWNED +1 box (or null for missing/null field).
                        let k = crate::string::lin_string_literal(key.as_ptr(), key.len() as u32);
                        let field_box = crate::sealed::lin_record_get_field(sealed, k);
                        let field_present = !field_box.is_null()
                            && (*(field_box as *const TaggedVal)).tag != TAG_NULL;
                        if !field_present {
                            if !field_box.is_null() { crate::tagged::lin_tagged_release(field_box); }
                            if nullable { continue; }
                            return Err(format!("missing required field \"{}\" at {}", key, path));
                        }
                        let base_len = path.len();
                        path.push('.');
                        path.push_str(key);
                        let r = validate(field_box as *const u8, desc, val_off, path);
                        crate::tagged::lin_tagged_release(field_box);
                        if r.is_ok() { path.truncate(base_len); }
                        r?;
                    }
                    Ok(())
                })();
            }
            return Err(format!("expected an object at {}", path))
        }
        KIND_MAP => {
            // `{ String: T }` (#148). Structural gate shared with the cheap `is <MapAlias>`:
            // object-shaped, string keys, and NOT the decode `Error` object (the discriminant
            // `is Error` uses). Then every value must conform to the value schema.
            if crate::tagged::lin_is_string_map(value) == 0 {
                return Err(format!("expected a string-keyed object at {}", path));
            }
            let val_off = desc.u32_at(node + 1) as usize;
            // `Json`/`AnyVal` values: nothing to check per entry (keeps `is M` O(1)).
            if desc.u8_at(val_off) == KIND_JSON {
                return Ok(());
            }
            let (map, owned) = if tag == TAG_MAP {
                (payload as *const LinMap, false)
            } else {
                // TAG_RECORD / TAG_SUMNODE: materialise a real LinMap to walk (rare path).
                (crate::map::dynamic_to_map(value as *const TaggedVal) as *const LinMap, true)
            };
            let r = validate_map_values(map, desc, val_off, path);
            if owned {
                crate::map::lin_map_release(map as *mut LinMap);
            }
            r
        }
        KIND_UNION => {
            let nvariants = desc.u32_at(node + 1) as usize;
            // First structurally-matching variant wins (ADR-031). Probe each in order against the
            // SHARED path, restoring its length after each probe so a failed variant's descent
            // doesn't pollute the reported path — same save-len/truncate pattern used for
            // object/array fields (avoids cloning the whole path per variant).
            let base_len = path.len();
            for i in 0..nvariants {
                let off = desc.u32_at(node + 5 + i * 4) as usize;
                if validate(value, desc, off, path).is_ok() {
                    path.truncate(base_len);
                    return Ok(());
                }
                path.truncate(base_len);
            }
            Err(format!("value at {} matched none of the expected variants", path))
        }
        _ => Ok(()),
    }
}


/// Validate every value of a string-keyed `map` against the value node. Borrows keys and values
/// straight out of the map (no per-entry allocation); each value is copied by value (16 bytes,
/// no retain) because `lin_map_get`'s result may point into a small thread-local ring that a
/// nested lookup would overwrite.
unsafe fn validate_map_values(
    map: *const LinMap,
    desc: &Desc,
    val_off: usize,
    path: &mut String,
) -> Result<(), String> {
    if map.is_null() {
        return Ok(());
    }
    let len = (*map).len as usize;
    for i in 0..len {
        let key = *(*map).order.add(i) as *const crate::string::LinString;
        let p = crate::map::lin_map_get(map, key);
        if p.is_null() {
            continue;
        }
        let v: TaggedVal = *p;
        let base_len = path.len();
        path.push('.');
        path.push_str((*key).as_str());
        validate(&v as *const TaggedVal as *const u8, desc, val_off, path)?;
        path.truncate(base_len);
    }
    Ok(())
}

/// Numeric value of any numeric tag as `f64` (the shared `tagged_as_f64` covers only the
/// widths JSON decoding produces; a map value may carry any width).
unsafe fn num_as_f64(tag: u8, payload: u64) -> f64 {
    match tag {
        TAG_INT8 => payload as i8 as f64,
        TAG_INT16 => payload as i16 as f64,
        TAG_UINT8 => payload as u8 as f64,
        TAG_UINT16 => payload as u16 as f64,
        TAG_UINT32 => payload as u32 as f64,
        _ => tagged_as_f64(tag, payload),
    }
}

/// Integer value of any numeric tag (a float-tagged value was validated integral).
unsafe fn num_as_i128(tag: u8, payload: u64) -> i128 {
    match tag {
        TAG_FLOAT32 | TAG_FLOAT64 => tagged_as_f64(tag, payload) as i128,
        TAG_UINT64 => payload as u128 as i128,
        TAG_INT8 | TAG_INT16 | TAG_INT32 | TAG_INT64 => (payload as i64) as i128,
        TAG_UINT8 | TAG_UINT16 | TAG_UINT32 => payload as i128,
        _ => num_as_f64(tag, payload) as i128,
    }
}

/// True when a map whose value node has this kind may need rebuilding to carry the target value
/// representation (numeric conversion, nested map, or a union that may hold a map).
unsafe fn map_values_need_convert(desc: &Desc, val_off: usize) -> bool {
    matches!(desc.u8_at(val_off), KIND_INT | KIND_FLOAT | KIND_MAP | KIND_UNION)
}

/// Produce an owned box of an already-validated `value` in the representation `node` describes.
/// Only string-keyed maps and numeric leaves under them are converted; everything else is an
/// owned clone (zero structural copy), as before.
unsafe fn convert(value: *const u8, desc: &Desc, node: usize) -> *mut u8 {
    let (tag, payload) = tag_payload(value);
    match desc.u8_at(node) {
        KIND_FLOAT if is_numeric_tag(tag) => {
            if desc.u8_at(node + 1) == 4 {
                if tag == TAG_FLOAT32 { return lin_tagged_clone(value); }
                alloc_tagged(TAG_FLOAT32, (num_as_f64(tag, payload) as f32).to_bits() as u64)
            } else {
                if tag == TAG_FLOAT64 { return lin_tagged_clone(value); }
                alloc_tagged(TAG_FLOAT64, num_as_f64(tag, payload).to_bits())
            }
        }
        KIND_INT if is_numeric_tag(tag) => {
            let width = desc.u8_at(node + 1);
            let signed = desc.u8_at(node + 2) != 0;
            let target = match (width, signed) {
                (1, true) => TAG_INT8, (2, true) => TAG_INT16, (4, true) => TAG_INT32, (_, true) => TAG_INT64,
                (1, false) => TAG_UINT8, (2, false) => TAG_UINT16, (4, false) => TAG_UINT32, (_, false) => TAG_UINT64,
            };
            if tag == target { return lin_tagged_clone(value); }
            let n = num_as_i128(tag, payload);
            let pl = if signed { (n as i64) as u64 } else { n as u64 };
            alloc_tagged(target, pl)
        }
        KIND_MAP => convert_map(value, desc, node),
        KIND_UNION => {
            // The first variant that validates is the one `fromJson` chose; only a map variant
            // needs a converted representation.
            let n = desc.u32_at(node + 1) as usize;
            let mut scratch = String::new();
            for i in 0..n {
                let off = desc.u32_at(node + 5 + i * 4) as usize;
                if validate(value, desc, off, &mut scratch).is_ok() {
                    return if desc.u8_at(off) == KIND_MAP { convert(value, desc, off) } else { lin_tagged_clone(value) };
                }
                scratch.clear();
            }
            lin_tagged_clone(value)
        }
        _ => lin_tagged_clone(value),
    }
}

/// Build the `{ String: T }` result: a fresh `LinMap` whose values carry `T`'s representation.
/// A TAG_RECORD / sum-node input is materialised through `dynamic_to_map`; a map whose values
/// need no conversion is returned zero-copy.
unsafe fn convert_map(value: *const u8, desc: &Desc, node: usize) -> *mut u8 {
    let (tag, payload) = tag_payload(value);
    let val_off = desc.u32_at(node + 1) as usize;
    if tag == TAG_MAP && !map_values_need_convert(desc, val_off) {
        return lin_tagged_clone(value);
    }
    let (src, owned) = if tag == TAG_MAP {
        (payload as *const LinMap, false)
    } else {
        (crate::map::dynamic_to_map(value as *const TaggedVal) as *const LinMap, true)
    };
    let len = if src.is_null() { 0 } else { (*src).len as usize };
    let out = crate::map::lin_map_alloc(len as u32, KEY_KIND_STRING);
    for i in 0..len {
        let key = *(*src).order.add(i) as *mut crate::string::LinString;
        let p = crate::map::lin_map_get(src, key);
        if p.is_null() {
            continue;
        }
        let v: TaggedVal = *p;
        let conv = convert(&v as *const TaggedVal as *const u8, desc, val_off);
        crate::map::lin_map_set(out, key, conv as *const TaggedVal);
        crate::tagged::lin_tagged_release(conv);
    }
    if owned {
        crate::map::lin_map_release(src as *mut LinMap);
    }
    alloc_tagged(TAG_MAP, out as u64)
}

/// Decode/validate `value` (a Json `TaggedVal*`) against the schema `desc`. Returns an owned
/// clone of `value` on success, or a fresh `Error` object on the first mismatch (ADR-031). The
/// input is borrowed (never consumed).
#[no_mangle]
pub unsafe extern "C" fn lin_from_json(value: *const u8, desc: *const u8) -> *mut u8 {
    let d = Desc { base: desc };
    let mut path = String::from("$");
    match validate(value, &d, 0, &mut path) {
        // Only a string-keyed map (or a union that may hold one) is rebuilt; every other target
        // keeps the zero-copy clone (#148).
        Ok(()) if matches!(d.u8_at(0), KIND_MAP | KIND_UNION) => convert(value, &d, 0),
        Ok(()) => lin_tagged_clone(value),
        Err(msg) => make_decode_error(&msg, &path),
    }
}

/// Deep structural type test for `is <ObjectType>` (ADR-036). Runs the SAME validator the
/// `fromJson` decoder uses (`validate`) against the schema descriptor `desc` and returns
/// `1` when `value` fully conforms to the target type (recursively, with fromJson's number
/// policy), `0` otherwise. The input is borrowed (never cloned/consumed); the descriptor is a
/// static const global. The mismatch error string is discarded (cold path).
#[no_mangle]
pub unsafe extern "C" fn lin_matches_schema(value: *const u8, desc: *const u8) -> u8 {
    let d = Desc { base: desc };
    let mut p = String::new();
    validate(value, &d, 0, &mut p).is_ok() as u8
}
