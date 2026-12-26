//! `fromJson` generic type-directed decoder (ADR-028).
//!
//! `lin_from_json(value, descriptor)` validates an AnyVal value (`TaggedVal*`) against a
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
    TAG_UINT8, TAG_UINT16, TAG_UINT32, TAG_UINT64, TAG_FLOAT32, TAG_FLOAT64, TAG_FUNCTION,
    TAG_STR, TAG_ARRAY, TAG_RECORD, TAG_MAP, TAG_SUMNODE,
    alloc_tagged, string_map_shape,
};
use crate::map::{LinMap, KEY_KIND_STRING};
use crate::narrow::{Plan, Want};

// Descriptor opcodes — keep in sync with DescEncoder in lin-codegen.
pub(crate) const KIND_JSON: u8 = 0;
pub(crate) const KIND_NULL: u8 = 1;
pub(crate) const KIND_BOOL: u8 = 2;
pub(crate) const KIND_STRING: u8 = 3;
pub(crate) const KIND_INT: u8 = 4;
pub(crate) const KIND_FLOAT: u8 = 5;
pub(crate) const KIND_ARRAY: u8 = 6;
pub(crate) const KIND_FIXED: u8 = 7;
pub(crate) const KIND_OBJECT: u8 = 8;
pub(crate) const KIND_UNION: u8 = 9;
pub(crate) const KIND_STRLIT: u8 = 10;
pub(crate) const KIND_MAP: u8 = 11;
const KIND_CONV: u8 = 12;
pub(crate) const KIND_FUNCTION: u8 = 13;

/// Validation context. `is_mode`: the `is <T>` test (no conversion follows, and the decode `Error`
/// object is not a string map). `in_map`: strict numerics — numeric representations must match
/// exactly. Set under a string-keyed map's values and, in `is` mode, everywhere (#207).
#[derive(Clone, Copy)]
struct Cx {
    is_mode: bool,
    in_map: bool,
    /// A float is not an integer, whatever its value (the `AnyVal` conversion rule).
    strict_int: bool,
    /// The check of an `AnyVal` conversion, which builds nothing: a list element is held to
    /// `strict_int`, a record field is not (an integral float converts into an integer field).
    checking: bool,
    /// Where to record the lists to repack or mark if the whole value matches; null for a test or
    /// decode that changes nothing.
    plan: *mut Plan,
}

impl Cx {
    /// What the check holds a value to: two checks of one value differ in outcome only where these do.
    fn mode(self) -> u8 {
        self.is_mode as u8 | (self.in_map as u8) << 1 | (self.strict_int as u8) << 2 | (self.checking as u8) << 3
    }
}

/// A refusal, worded only where someone reads it: `is` takes the answer alone.
macro_rules! refuse {
    ($cx:expr, $($arg:tt)*) => {
        Err(if $cx.is_mode { String::new() } else { format!($($arg)*) })
    };
}

/// Read-only cursor over the descriptor blob. The blob is a static const global (never freed).
#[derive(Default)]
pub(crate) struct Desc {
    pub(crate) base: *const u8,
}

impl Desc {
    #[inline]
    pub(crate) unsafe fn u8_at(&self, off: usize) -> u8 {
        *self.base.add(off)
    }
    #[inline]
    unsafe fn u16_at(&self, off: usize) -> u16 {
        let p = self.base.add(off);
        u16::from_le_bytes([*p, *p.add(1)])
    }
    #[inline]
    pub(crate) unsafe fn u32_at(&self, off: usize) -> u32 {
        let p = self.base.add(off);
        u32::from_le_bytes([*p, *p.add(1), *p.add(2), *p.add(3)])
    }
    /// The one value the `KIND_INT` node at `node` accepts, for an integer literal type.
    #[inline]
    unsafe fn int_literal(&self, node: usize) -> Option<i64> {
        (self.u8_at(node + 2) == 2).then(|| self.i64_at(node + 3))
    }
    #[inline]
    unsafe fn i64_at(&self, off: usize) -> i64 {
        let mut b = [0u8; 8];
        std::ptr::copy_nonoverlapping(self.base.add(off), b.as_mut_ptr(), 8);
        i64::from_le_bytes(b)
    }
    #[inline]
    unsafe fn i128_at(&self, off: usize) -> i128 {
        let mut b = [0u8; 16];
        std::ptr::copy_nonoverlapping(self.base.add(off), b.as_mut_ptr(), 16);
        i128::from_le_bytes(b)
    }
    #[inline]
    unsafe fn str_at(&self, off: usize, len: usize) -> &str {
        let slice = std::slice::from_raw_parts(self.base.add(off), len);
        std::str::from_utf8_unchecked(slice)
    }
}

impl Desc {
    /// The `(name, value node)` of each field of the `KIND_OBJECT` node at `node`.
    pub(crate) unsafe fn object_fields(&self, node: usize) -> impl Iterator<Item = (&'static str, usize)> + '_ {
        let mut at = node + 5;
        (0..self.u32_at(node + 1)).map(move |_| {
            let len = self.u16_at(at) as usize;
            let name: &'static str = std::mem::transmute::<&str, &'static str>(self.str_at(at + 2, len));
            let value = self.u32_at(at + 2 + len + 1) as usize;
            at += 2 + len + 1 + 4;
            (name, value)
        })
    }
}

/// `(tag, payload)` of a (possibly null) boxed AnyVal value.
unsafe fn tag_payload(v: *const u8) -> (u8, u64) {
    if v.is_null() {
        return (TAG_NULL, 0);
    }
    let tv = &*(v as *const TaggedVal);
    (tv.tag, tv.payload)
}

/// A string, number or Boolean as a fault message shows it.
unsafe fn scalar_text(value: *const u8) -> Option<String> {
    let (tag, payload) = tag_payload(value);
    match tag {
        TAG_STR => Some(format!("\"{}\"", (*(payload as *const crate::string::LinString)).as_str())),
        TAG_BOOL => Some((payload != 0).to_string()),
        TAG_FLOAT32 | TAG_FLOAT64 => Some(format!("{:?}", tagged_as_f64(tag, payload))),
        t if is_numeric_tag(t) => Some(num_as_i128(t, payload).to_string()),
        _ => None,
    }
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
    cx: Cx,
) -> Result<(), String> {
    if !matches!(tag_payload(value).0, TAG_ARRAY | TAG_MAP | TAG_RECORD | TAG_SUMNODE) {
        return validate_node(value, desc, node, path, cx);
    }
    if crate::deep::stack_low() {
        return validate_deep(value, desc, node, path, cx);
    }
    if reached_elsewhere(value) {
        return validate_shared(value, desc, node, path, cx);
    }
    validate_node(value, desc, node, path, cx)
}

/// Whether the container in `value` has a second owner, so that a walk may reach it again: by another path, or
/// because it holds itself.
#[inline(always)]
unsafe fn reached_elsewhere(value: *const u8) -> bool {
    let payload = tag_payload(value).1;
    payload != 0 && crate::string::rc_peek(payload as *const u32) > 1
}

/// [`validate`] on a new stack when this one is running out.
#[cold]
#[inline(never)]
unsafe fn validate_deep(
    value: *const u8,
    desc: &Desc,
    node: usize,
    path: &mut String,
    cx: Cx,
) -> Result<(), String> {
    if !crate::deep::room() {
        return crate::deep::on_new_stack(|| validate(value, desc, node, path, cx));
    }
    // The first level of a thread comes here to find its stack's bounds, and is not a deep one.
    if reached_elsewhere(value) {
        return validate_shared(value, desc, node, path, cx);
    }
    validate_node(value, desc, node, path, cx)
}

/// [`validate`] for a value the walk may reach again: one it has already met, in this mode, is taken to pass, which
/// is right both for a value checked before and for one still being checked. So each is walked once.
#[inline(never)]
unsafe fn validate_shared(
    value: *const u8,
    desc: &Desc,
    node: usize,
    path: &mut String,
    cx: Cx,
) -> Result<(), String> {
    // A record of scalars cannot contain itself, and walking it again costs no more than remembering it.
    if holds_only_scalars(desc, node) {
        return validate_node(value, desc, node, path, cx);
    }
    let Some(mark) = crate::deep::meet(value as *const TaggedVal, desc.base as usize + node, cx.mode()) else {
        return Ok(());
    };
    let result = validate_node(value, desc, node, path, cx);
    if result.is_err() {
        crate::deep::forget_since(mark);
    }
    result
}

unsafe fn holds_only_scalars(desc: &Desc, node: usize) -> bool {
    let inner = |node: usize| if desc.u8_at(node) == KIND_CONV { desc.u32_at(node + 1) as usize } else { node };
    let node = inner(node);
    if desc.u8_at(node) != KIND_OBJECT {
        return false;
    }
    let mut cur = node + 5;
    (0..desc.u32_at(node + 1)).all(|_| {
        let klen = desc.u16_at(cur) as usize;
        let field = inner(desc.u32_at(cur + 2 + klen + 1) as usize);
        cur += 2 + klen + 1 + 4;
        matches!(desc.u8_at(field), KIND_NULL | KIND_BOOL | KIND_STRING | KIND_INT | KIND_FLOAT | KIND_STRLIT)
    })
}

unsafe fn validate_node(
    value: *const u8,
    desc: &Desc,
    node: usize,
    path: &mut String,
    cx: Cx,
) -> Result<(), String> {
    let kind = desc.u8_at(node);
    let (tag, payload) = tag_payload(value);

    // A keep-packed sum node is validated through its map view. A record of another variant is
    // refused from the node's discriminant, without building the view.
    if tag == TAG_SUMNODE && kind != KIND_JSON {
        if other_variant(payload as *const u8, desc, node) {
            return refuse!(cx, "expected another variant at {}", path);
        }
        let m = crate::map::dynamic_to_map(value as *const TaggedVal);
        let boxed = alloc_tagged(TAG_MAP, m as u64);
        let r = validate(boxed as *const u8, desc, node, path, cx);
        crate::tagged::lin_tagged_release(boxed);
        return r;
    }

    match kind {
        KIND_JSON => Ok(()),
        KIND_FUNCTION => {
            if tag == TAG_FUNCTION {
                Ok(())
            } else {
                refuse!(cx, "expected a function at {}", path)
            }
        }
        KIND_NULL => {
            if tag == TAG_NULL {
                Ok(())
            } else {
                refuse!(cx, "expected Null at {}", path)
            }
        }
        KIND_BOOL => {
            if tag == TAG_BOOL {
                Ok(())
            } else {
                refuse!(cx, "expected Boolean at {}", path)
            }
        }
        KIND_STRING => {
            if tag == TAG_STR {
                Ok(())
            } else {
                refuse!(cx, "expected String at {}", path)
            }
        }
        KIND_STRLIT => {
            // Node layout: KIND_STRLIT, u16 lit_len, lit_bytes.
            let lit_len = desc.u16_at(node + 1) as usize;
            let expected = desc.str_at(node + 3, lit_len);
            if tag != TAG_STR {
                return refuse!(cx, "expected \"{}\" at {}", expected, path);
            }
            let s = &*(payload as *const crate::string::LinString);
            if s.as_str() == expected {
                Ok(())
            } else {
                refuse!(cx, "expected \"{}\" at {}, got \"{}\"", expected, path, s.as_str())
            }
        }
        KIND_INT => {
            let width = desc.u8_at(node + 1);
            let signed = desc.u8_at(node + 2) != 0;
            if !is_numeric_tag(tag) {
                return refuse!(cx, "expected an integer at {}", path);
            }
            // A float-tagged number must be integral to satisfy an integer target. Under a map in
            // `is` mode nothing converts, so a float-tagged value cannot be read as an integer.
            // Inside a value, `fromJson` takes no float for an integer literal, as `is` does not.
            let literal = desc.int_literal(node);
            let float_literal = literal.is_some() && !cx.is_mode && !cx.checking && path != "$";
            if (cx.strict_int || cx.is_mode && cx.in_map || float_literal) && (tag == TAG_FLOAT32 || tag == TAG_FLOAT64) {
                return refuse!(cx, "expected an integer at {}", path);
            }
            let as_int: i128 = match tag {
                TAG_FLOAT32 | TAG_FLOAT64 => {
                    let f = tagged_as_f64(tag, payload);
                    if f.fract() != 0.0 || !f.is_finite() {
                        return refuse!(cx, "expected an integer at {}, got a non-integral number", path);
                    }
                    if cx.checking {
                        WHOLE_FLOAT.with(|seen| seen.set(true));
                    }
                    f as i128
                }
                _ => num_as_i128(tag, payload),
            };
            let (lo, hi) = int_range(width, signed);
            if let Some(literal) = literal.filter(|l| as_int != *l as i128) {
                refuse!(cx, "expected {} at {}, got {}", literal, path, as_int)
            } else if as_int < lo || as_int > hi {
                refuse!(cx, "integer at {} is out of range for the target type", path)
            } else {
                Ok(())
            }
        }
        KIND_FLOAT => {
            // Any number satisfies a float target; in `is` mode under a map the exact float
            // width is required (an integer's bits are not a float's).
            if cx.is_mode && cx.in_map {
                let exact = if desc.u8_at(node + 1) == 4 { TAG_FLOAT32 } else { TAG_FLOAT64 };
                return if tag == exact { Ok(()) } else { refuse!(cx, "expected a float at {}", path) };
            }
            if is_numeric_tag(tag) {
                Ok(())
            } else {
                refuse!(cx, "expected a number at {}", path)
            }
        }
        KIND_ARRAY => {
            if tag != TAG_ARRAY {
                return refuse!(cx, "expected an array at {}", path);
            }
            let cx = Cx { strict_int: cx.checking || cx.strict_int, ..cx };
            let elem_off = desc.u32_at(node + 1) as usize;
            let arr = lin_unbox_ptr(value) as *const LinArray;
            let len = if arr.is_null() { 0 } else { lin_array_length(arr) };
            if len == 0 && !arr.is_null() && (*arr).elem_tag == TAG_BOOL {
                crate::narrow::untype_empty_flags(arr as *mut LinArray);
            }
            if cx.is_mode && !arr.is_null() {
                if let Some(fits) = packed_fits(desc, elem_off, (*arr).elem_tag) {
                    return if fits { Ok(()) } else { refuse!(cx, "expected another element type at {}", path) };
                }
                if (*arr).elem_tag == 0xFF && number_tag(desc, elem_off).is_some() && crate::narrow::is_kept(arr) {
                    return refuse!(cx, "expected another element type at {}", path);
                }
            }
            // A packed list of the target's own element type has nothing left to check.
            if cx.checking && !arr.is_null() && packed_fits(desc, elem_off, (*arr).elem_tag) == Some(true) {
                return Ok(());
            }
            // So has a list of packed records whose layout holds the target's fields at their types.
            if cx.checking
                && !arr.is_null()
                && matches!((*arr).elem_tag, crate::array::SEALED_ARRAY_TAG | crate::array::SEALED_PTR_ARRAY_TAG)
                && layout_proves(desc, elem_off, (*arr).elem_named_desc, 0)
            {
                return Ok(());
            }
            // And a list stamped as holding only strings: every store into it is checked.
            if cx.checking
                && !arr.is_null()
                && desc.u8_at(unwrap_node(desc, elem_off)) == KIND_STRING
                && crate::shape::holds_only_strings(arr)
            {
                return Ok(());
            }
            // Scalar elements are checked where they lie. A failure falls through to the walk below,
            // which names the element.
            let scalars_fit = !arr.is_null() && (*arr).elem_tag == 0xFF && is_scalar(desc, elem_off) && {
                let slots = std::slice::from_raw_parts((*arr).data, len as usize);
                let leaf = unwrap_node(desc, elem_off);
                let literal = desc.u8_at(leaf) == KIND_INT && desc.int_literal(leaf).is_some();
                let exact = if literal { None } else { number_tag(desc, elem_off) };
                let ints = (desc.u8_at(leaf) == KIND_INT && !literal)
                    .then(|| int_range(desc.u8_at(leaf + 1), desc.u8_at(leaf + 2) != 0));
                let mut unused = String::new();
                slots.iter().all(|slot| {
                    Some(slot.tag) == exact
                        || ints.is_some_and(|(lo, hi)| {
                            is_numeric_tag(slot.tag)
                                && !matches!(slot.tag, TAG_FLOAT32 | TAG_FLOAT64)
                                && (lo..=hi).contains(&num_as_i128(slot.tag, slot.payload))
                        })
                        || validate(slot as *const _ as *const u8, desc, elem_off, &mut unused, cx).is_ok()
                })
            };
            for i in 0..if scalars_fit { 0 } else { len } {
                let elem = crate::array::lin_array_get_tagged(arr, i);
                let base_len = path.len();
                // Append the index directly into `path` (no throwaway String — this is the hot
                // success path); the formatted location is only ever read on error.
                if !cx.is_mode {
                    let _ = write!(path, "[{}]", i);
                }
                let r = validate(elem as *const u8, desc, elem_off, path, cx);
                // lin_array_get_tagged allocates a fresh box we own; free it.
                crate::tagged::lin_tagged_release(elem as *mut u8);
                // On error, leave `path` at the failure site for the reported location.
                r?;
                path.truncate(base_len);
            }
            if !cx.plan.is_null() && !arr.is_null() && (*arr).elem_tag == 0xFF {
                if let Some(tag) = number_tag(desc, elem_off) {
                    (*cx.plan).push(arr as *mut LinArray, Want::Pack(tag));
                } else if non_number_slots(desc, elem_off) {
                    (*cx.plan).push(arr as *mut LinArray, Want::Keep);
                }
            }
            Ok(())
        }
        KIND_FIXED => {
            if tag != TAG_ARRAY {
                return refuse!(cx, "expected a fixed-length array at {}", path);
            }
            let cx = Cx { strict_int: cx.checking || cx.strict_int, ..cx };
            let count = desc.u32_at(node + 1) as usize;
            let arr = lin_unbox_ptr(value) as *const LinArray;
            let len = if arr.is_null() { 0 } else { lin_array_length(arr) } as usize;
            if len != count {
                return refuse!(cx, "expected an array of length {} at {}, got length {}", count, path, len);
            }
            // What a declared list or tuple holds is already stored as its owner reads it.
            let declared = !arr.is_null() && (*arr).elem_tag == 0xFF && !crate::shape::list_shape(arr).is_null();
            let cx = Cx { plan: if declared { std::ptr::null_mut() } else { cx.plan }, ..cx };
            for i in 0..count {
                let off = desc.u32_at(node + 5 + i * 4) as usize;
                let elem = crate::array::lin_array_get_tagged(arr, i as i64);
                let base_len = path.len();
                if !cx.is_mode {
                    let _ = write!(path, "[{}]", i);
                }
                let r = validate(elem as *const u8, desc, off, path, cx);
                crate::tagged::lin_tagged_release(elem as *mut u8);
                r?;
                path.truncate(base_len);
            }
            // A tuple of one numeric type is also a `T[]`, so it is stored as one.
            if !cx.plan.is_null() && !arr.is_null() && (*arr).elem_tag == 0xFF && count > 0 {
                let tags: Vec<Option<u8>> =
                    (0..count).map(|i| number_tag(desc, desc.u32_at(node + 5 + i * 4) as usize)).collect();
                if let Some(tag) = tags[0] {
                    if tags.iter().all(|t| *t == Some(tag)) {
                        (*cx.plan).push(arr as *mut LinArray, Want::Pack(tag));
                    }
                }
            }
            Ok(())
        }
        KIND_OBJECT => {
            let cx = Cx { strict_int: cx.strict_int && !cx.checking, ..cx };
            // Accept TAG_RECORD (sealed struct, Stage 6a) and TAG_MAP (map-backed structural types).
            // Field lookup goes through lin_map_get_bytes_into for TAG_MAP (no temp LinString alloc).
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
                        let found = if map.is_null() {
                            None
                        } else {
                            crate::map::map_value_bytes(map, key.as_ptr(), key.len() as u32)
                        };
                        let field: *const TaggedVal = found.as_ref().map_or(std::ptr::null(), |v| v);
                        let field_present = !field.is_null() && (*field).tag != TAG_NULL;
                        if !field_present {
                            // A key that is present with the value `null` satisfies an `AnyVal` field.
                            if nullable || (!field.is_null() && desc.u8_at(val_off) == KIND_JSON) { continue; }
                            return refuse!(cx, "missing required field \"{}\" at {}", key, path);
                        }
                        let base_len = path.len();
                        if !cx.is_mode {
                            path.push('.');
                        }
                        if !cx.is_mode {
                            path.push_str(key);
                        }
                        let r = validate(field as *const u8, desc, val_off, path, cx);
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
                    return refuse!(cx, "expected an object at {}", path);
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
                        let (declared, field_box) = crate::sealed::record_get_field_found(sealed, key.as_bytes());
                        if !cx.plan.is_null() {
                            let desc = *(sealed.add(16) as *const *const u8);
                            crate::shape::stamp_field(desc, key.as_bytes(), field_box as *const TaggedVal);
                        }
                        let field_present = !field_box.is_null()
                            && (*(field_box as *const TaggedVal)).tag != TAG_NULL;
                        if !field_present {
                            if !field_box.is_null() { crate::tagged::lin_tagged_release(field_box); }
                            // A declared `AnyVal` field reading null is the value `null`; a key the record
                            // does not declare at all is still missing.
                            if nullable || (declared && desc.u8_at(val_off) == KIND_JSON) { continue; }
                            return refuse!(cx, "missing required field \"{}\" at {}", key, path);
                        }
                        let base_len = path.len();
                        if !cx.is_mode {
                            path.push('.');
                        }
                        if !cx.is_mode {
                            path.push_str(key);
                        }
                        let r = validate(field_box as *const u8, desc, val_off, path, cx);
                        crate::tagged::lin_tagged_release(field_box);
                        if r.is_ok() { path.truncate(base_len); }
                        r?;
                    }
                    Ok(())
                })();
            }
            return refuse!(cx, "expected an object at {}", path)
        }
        KIND_CONV => validate(value, desc, desc.u32_at(node + 1) as usize, path, cx),
        // An integer-keyed `{ Int32: T }` map (#247): `fromJson` rebuilds it via `decode_int_map`;
        // the pure validate walk (`is`) checks the same shape, keys and values without building.
        KIND_MAP if desc.u8_at(node + 6) != 0 => validate_int_map(value, desc, node, path, cx),
        KIND_MAP => {
            // `{ String: T }` (#148): object-shaped with string keys; in `is` mode also NOT the
            // decode `Error` object (the discriminant `is Error` uses — a legitimate JSON object of
            // that shape must still decode via `fromJson`). Then every value must conform.
            if !string_map_shape(value, cx.is_mode) {
                return refuse!(cx, "expected a string-keyed object at {}", path);
            }
            let val_off = desc.u32_at(node + 1) as usize;
            // `AnyVal` values: nothing to check per entry (keeps `is M` O(1)).
            if desc.u8_at(val_off) == KIND_JSON {
                return Ok(());
            }
            let vcx = Cx { in_map: true, ..cx };
            match tag {
                TAG_MAP => validate_map_values(payload as *const LinMap, desc, val_off, path, vcx),
                TAG_RECORD => validate_record_as_map(payload as *const u8, desc, val_off, path, vcx),
                _ => {
                    // Sum node: materialise (rare).
                    let m = crate::map::dynamic_to_map(value as *const TaggedVal);
                    let r = validate_map_values(m as *const LinMap, desc, val_off, path, vcx);
                    crate::map::lin_map_release(m);
                    r
                }
            }
        }
        KIND_UNION => {
            let nvariants = desc.u32_at(node + 1) as usize;
            // First structurally-matching variant wins (ADR-028). Probe each in order against the
            // SHARED path, restoring its length after each probe so a failed variant's descent
            // doesn't pollute the reported path — same save-len/truncate pattern used for
            // object/array fields (avoids cloning the whole path per variant).
            let base_len = path.len();
            for i in 0..nvariants {
                let off = desc.u32_at(node + 5 + i * 4) as usize;
                let planned = if cx.plan.is_null() { 0 } else { (*cx.plan).len() };
                if validate(value, desc, off, path, cx).is_ok() {
                    path.truncate(base_len);
                    return Ok(());
                }
                if !cx.plan.is_null() {
                    (*cx.plan).truncate(planned);
                }
                path.truncate(base_len);
            }
            // A check says what is wrong with the one variant the value's literal fields select.
            if cx.checking {
                let mut selected = (0..nvariants)
                    .map(|i| desc.u32_at(node + 5 + i * 4) as usize)
                    .filter(|&off| selects_variant(value, desc, off) == Some(true));
                if let (Some(off), None) = (selected.next(), selected.next()) {
                    validate(value, desc, off, path, cx)?;
                }
            }
            if cx.is_mode {
                return Err(String::new());
            }
            let got = if cx.checking { scalar_text(value) } else { None };
            Err(match got {
                Some(got) => format!("value at {} matched none of the expected variants, got {}", path, got),
                None => format!("value at {} matched none of the expected variants", path),
            })
        }
        _ => Ok(()),
    }
}


/// Whether every record of the layout `named` is a value of the node at `node`: each of its fields
/// is stored as exactly the wanted type.
unsafe fn layout_proves(desc: &Desc, node: usize, named: *const u8, depth: u32) -> bool {
    use lin_common::tags::*;
    let node = unwrap_node(desc, node);
    if named.is_null() || depth > 8 || desc.u8_at(node) != KIND_OBJECT {
        return false;
    }
    desc.object_fields(node).all(|(name, off)| {
        let off = unwrap_node(desc, off);
        let kind = desc.u8_at(off);
        let mut proved = false;
        crate::sealed::record_walk_fields(named, |field, _, nkind, nested| {
            if field != name.as_bytes() {
                return;
            }
            proved = match kind {
                KIND_JSON => true,
                KIND_BOOL => nkind == NKIND_BOOL,
                KIND_STRING => nkind == NKIND_STRING,
                KIND_FLOAT => nkind == if desc.u8_at(off + 1) == 4 { NKIND_FLOAT32 } else { NKIND_FLOAT64 },
                KIND_INT if desc.int_literal(off).is_none() => {
                    let wanted = match (desc.u8_at(off + 1), desc.u8_at(off + 2) != 0) {
                        (1, true) => NKIND_INT8,
                        (2, true) => NKIND_INT16,
                        (4, true) => NKIND_INT32,
                        (8, true) => NKIND_INT64,
                        (1, false) => NKIND_UINT8,
                        (2, false) => NKIND_UINT16,
                        (4, false) => NKIND_UINT32,
                        _ => NKIND_UINT64,
                    };
                    nkind == wanted
                }
                KIND_OBJECT => nkind == NKIND_SEALED && layout_proves(desc, off, nested, depth + 1),
                _ => false,
            };
        });
        proved
    })
}

/// Whether the record node at `node` requires a different discriminant from the one `sum_node` has.
unsafe fn other_variant(sum_node: *const u8, desc: &Desc, node: usize) -> bool {
    let node = unwrap_node(desc, node);
    let Some((key, held)) = crate::sumnode::discriminant_of(sum_node) else { return false };
    desc.u8_at(node) == KIND_OBJECT
        && desc.object_fields(node).any(|(name, off)| {
            let off = unwrap_node(desc, off);
            name == (*key).as_str()
                && desc.u8_at(off) == KIND_STRLIT
                && desc.str_at(off + 3, desc.u16_at(off + 1) as usize) != (*held).as_str()
        })
}

/// Whether the object `value` holds every string-literal field of the record node at `node`; `None`
/// when that node has none, or `value` is not a map.
unsafe fn selects_variant(value: *const u8, desc: &Desc, node: usize) -> Option<bool> {
    let node = unwrap_node(desc, node);
    let (tag, payload) = tag_payload(value);
    if desc.u8_at(node) != KIND_OBJECT || tag != TAG_MAP || payload == 0 {
        return None;
    }
    let mut literals = None;
    for (name, off) in desc.object_fields(node) {
        let off = unwrap_node(desc, off);
        if desc.u8_at(off) != KIND_STRLIT {
            continue;
        }
        let expected = desc.str_at(off + 3, desc.u16_at(off + 1) as usize);
        let field = crate::map::map_value_bytes(payload as *const LinMap, name.as_ptr(), name.len() as u32);
        let holds = field.is_some_and(|field| {
            field.tag == TAG_STR && (*(field.payload as *const crate::string::LinString)).as_str() == expected
        });
        if !holds {
            return Some(false);
        }
        literals = Some(true);
    }
    literals
}

/// Whether a packed list of element tag `tag` is a list of the node at `node`: its width decides,
/// whatever its length. `None` when the list is not packed, or the node has to see the elements.
unsafe fn packed_fits(desc: &Desc, node: usize, tag: u8) -> Option<bool> {
    if !matches!(tag, TAG_BOOL) && !is_numeric_tag(tag) {
        return None;
    }
    match desc.u8_at(node) {
        KIND_CONV => packed_fits(desc, desc.u32_at(node + 1) as usize, tag),
        KIND_JSON => Some(true),
        KIND_BOOL => Some(tag == TAG_BOOL),
        KIND_FLOAT => Some(tag == if desc.u8_at(node + 1) == 4 { TAG_FLOAT32 } else { TAG_FLOAT64 }),
        KIND_INT if desc.int_literal(node).is_some() => None,
        KIND_INT => Some(int_tag(desc.u8_at(node + 1), desc.u8_at(node + 2) != 0) == tag),
        KIND_UNION => {
            let n = desc.u32_at(node + 1) as usize;
            let fits = |i: usize| packed_fits(desc, desc.u32_at(node + 5 + i * 4) as usize, tag);
            if (0..n).any(|i| fits(i) == Some(true)) {
                Some(true)
            } else if (0..n).all(|i| fits(i) == Some(false)) {
                Some(false)
            } else {
                None
            }
        }
        KIND_STRLIT => None,
        _ => Some(false),
    }
}

unsafe fn is_scalar(desc: &Desc, node: usize) -> bool {
    matches!(
        desc.u8_at(unwrap_node(desc, node)),
        KIND_NULL | KIND_BOOL | KIND_INT | KIND_FLOAT | KIND_STRING | KIND_STRLIT
    )
}

/// The element tag a list of the node at `node` is packed with, when it is a list of one number type.
pub(crate) unsafe fn number_tag(desc: &Desc, node: usize) -> Option<u8> {
    match desc.u8_at(node) {
        KIND_CONV => number_tag(desc, desc.u32_at(node + 1) as usize),
        KIND_FLOAT => Some(if desc.u8_at(node + 1) == 4 { TAG_FLOAT32 } else { TAG_FLOAT64 }),
        KIND_INT => Some(int_tag(desc.u8_at(node + 1), desc.u8_at(node + 2) != 0)),
        _ => None,
    }
}

/// Whether holders of a list of the node at `node` read its slots as pointers or booleans, without
/// looking at how the list is stored. A union element is read through its tag.
unsafe fn non_number_slots(desc: &Desc, node: usize) -> bool {
    match desc.u8_at(node) {
        KIND_CONV => non_number_slots(desc, desc.u32_at(node + 1) as usize),
        KIND_BOOL | KIND_STRING | KIND_STRLIT | KIND_ARRAY | KIND_FIXED | KIND_OBJECT | KIND_MAP | KIND_FUNCTION => true,
        _ => false,
    }
}

fn int_tag(width: u8, signed: bool) -> u8 {
    match (width, signed) {
        (1, true) => TAG_INT8,
        (2, true) => TAG_INT16,
        (4, true) => TAG_INT32,
        (_, true) => TAG_INT64,
        (1, false) => TAG_UINT8,
        (2, false) => TAG_UINT16,
        (4, false) => TAG_UINT32,
        (_, false) => TAG_UINT64,
    }
}

/// Validate every value of a string-keyed `map` against the value node. Borrows keys and values
/// straight out of the map (no per-entry allocation); each value is copied by value (16 bytes,
/// no retain) because `lin_map_get_into`'s result may point into a small thread-local ring that a
/// nested lookup would overwrite.
unsafe fn validate_map_values(
    map: *const LinMap,
    desc: &Desc,
    val_off: usize,
    path: &mut String,
    cx: Cx,
) -> Result<(), String> {
    if map.is_null() {
        return Ok(());
    }
    // Fast pass: walk the slot table directly (no per-entry hash lookup, no path building — the
    // path is only ever read on error). Slot order is not insertion order, so a failure falls
    // through to the ordered walk below, which reports the first bad entry exactly as before.
    let mut scratch = String::new();
    if crate::map::map_try_for_each_value(map, |v| {
        validate(v as *const TaggedVal as *const u8, desc, val_off, &mut scratch, cx)
    })
    .is_ok()
    {
        return Ok(());
    }
    let len = (*map).len as usize;
    for i in 0..len {
        let key = crate::map::order_key(map, i) as *const crate::string::LinString;
        let Some(v) = crate::map::map_value(map, key) else {
            continue;
        };
        let base_len = path.len();
        if !cx.is_mode {
            path.push('.');
        }
        if !cx.is_mode {
            path.push_str((*key).as_str());
        }
        validate(&v as *const TaggedVal as *const u8, desc, val_off, path, cx)?;
        path.truncate(base_len);
    }
    Ok(())
}

/// Validate the fields of a sealed record (TAG_RECORD) as the values of a string map, walking
/// the record's fields directly (no LinMap materialisation).
unsafe fn validate_record_as_map(
    sealed: *const u8,
    desc: &Desc,
    val_off: usize,
    path: &mut String,
    cx: Cx,
) -> Result<(), String> {
    if sealed.is_null() {
        return Ok(());
    }
    let named_desc = *((sealed.add(16)) as *const *const u8);
    if named_desc.is_null() {
        return Ok(());
    }
    let mut result: Result<(), String> = Ok(());
    crate::sealed::record_walk_fields(named_desc, |name_bytes, offset, nkind, nested| {
        if result.is_err() {
            return;
        }
        let boxed = crate::sealed::box_field_value(sealed as *mut u8, offset, nkind, nested);
        if !cx.plan.is_null() {
            crate::shape::stamp_field(named_desc, name_bytes, boxed as *const TaggedVal);
        }
        let base_len = path.len();
        if !cx.is_mode {
            path.push('.');
        }
        if !cx.is_mode {
            path.push_str(std::str::from_utf8_unchecked(name_bytes));
        }
        let r = validate(boxed as *const u8, desc, val_off, path, cx);
        if !boxed.is_null() {
            crate::tagged::lin_tagged_release(boxed);
        }
        if r.is_ok() {
            path.truncate(base_len);
        }
        result = r;
    });
    result
}

/// Numeric value of any numeric tag as `f64`.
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

/// Integer value of any numeric tag, sign-extending the narrow signed tags and zero-extending
/// the unsigned ones. A float-tagged value truncates (callers check integrality first).
pub(crate) unsafe fn num_as_i128(tag: u8, payload: u64) -> i128 {
    match tag {
        TAG_FLOAT32 | TAG_FLOAT64 => tagged_as_f64(tag, payload) as i128,
        TAG_UINT64 => payload as u128 as i128,
        TAG_INT8 => (payload as i8) as i128,
        TAG_INT16 => (payload as i16) as i128,
        TAG_INT32 => (payload as i32) as i128,
        TAG_INT64 => (payload as i64) as i128,
        TAG_UINT8 => (payload as u8) as i128,
        TAG_UINT16 => (payload as u16) as i128,
        TAG_UINT32 => (payload as u32) as i128,
        _ => 0,
    }
}

/// The number boxed as `(tag, payload)` as an integer, or `None` when it has a fraction or is not
/// finite.
pub(crate) unsafe fn exact_int(tag: u8, payload: u64) -> Option<i128> {
    if matches!(tag, TAG_FLOAT32 | TAG_FLOAT64) {
        let f = tagged_as_f64(tag, payload);
        // The cast saturates, which leaves an out-of-range value out of every integer type's range.
        return (f.fract() == 0.0).then_some(f as i128);
    }
    Some(num_as_i128(tag, payload))
}

/// The number boxed as `(tag, payload)`, for an error message.
pub(crate) unsafe fn number_text(tag: u8, payload: u64) -> String {
    if matches!(tag, TAG_FLOAT32 | TAG_FLOAT64) {
        format!("{:?}", tagged_as_f64(tag, payload))
    } else {
        num_as_i128(tag, payload).to_string()
    }
}

/// Runtime tag of an integer target of `width` bytes.
fn int_elem_tag(width: u8, signed: bool) -> u8 {
    match (width, signed) {
        (1, true) => TAG_INT8, (2, true) => TAG_INT16, (4, true) => TAG_INT32, (_, true) => TAG_INT64,
        (1, false) => TAG_UINT8, (2, false) => TAG_UINT16, (4, false) => TAG_UINT32, (_, false) => TAG_UINT64,
    }
}

/// Follow a `KIND_CONV` wrapper to the node it wraps.
#[inline]
pub(crate) unsafe fn unwrap_node(desc: &Desc, node: usize) -> usize {
    if desc.u8_at(node) == KIND_CONV { desc.u32_at(node + 1) as usize } else { node }
}

/// Convert a validated numeric leaf inside a map to the target representation. `None` when the
/// value already carries a compatible representation: a float of the exact width for a float
/// target, any integer tag for an integer target (integer payloads are sign/zero-extended to 64
/// bits, so a wider read is exact). A float tag in an integer target is converted.
unsafe fn convert_scalar(value: *const u8, desc: &Desc, n: usize) -> Option<*mut u8> {
    let (tag, payload) = tag_payload(value);
    match desc.u8_at(n) {
        KIND_FLOAT => {
            if desc.u8_at(n + 1) == 4 {
                if tag == TAG_FLOAT32 { return None; }
                Some(alloc_tagged(TAG_FLOAT32, (num_as_f64(tag, payload) as f32).to_bits() as u64))
            } else {
                if tag == TAG_FLOAT64 { return None; }
                Some(alloc_tagged(TAG_FLOAT64, num_as_f64(tag, payload).to_bits()))
            }
        }
        KIND_INT => {
            if tag != TAG_FLOAT32 && tag != TAG_FLOAT64 { return None; }
            let width = desc.u8_at(n + 1);
            let signed = desc.u8_at(n + 2) != 0;
            let target = match (width, signed) {
                (1, true) => TAG_INT8, (2, true) => TAG_INT16, (4, true) => TAG_INT32, (_, true) => TAG_INT64,
                (1, false) => TAG_UINT8, (2, false) => TAG_UINT16, (4, false) => TAG_UINT32, (_, false) => TAG_UINT64,
            };
            let n128 = num_as_i128(tag, payload);
            let pl = if signed { (n128 as i64) as u64 } else { n128 as u64 };
            Some(alloc_tagged(target, pl))
        }
        _ => None,
    }
}

/// Fused validate + convert (fromJson). `Ok(None)`: the value is valid as-is (the caller keeps
/// the original). `Ok(Some(box))`: valid, and `box` (owned) is its converted replacement. Only
/// subtrees under a string-keyed map (or wrapped in `KIND_CONV` because they contain one) are
/// walked here; everything else is plain `validate`, so records/arrays without maps keep the
/// zero-copy path.
pub(crate) unsafe fn decode(
    value: *const u8,
    desc: &Desc,
    node: usize,
    path: &mut String,
    in_map: bool,
) -> Result<Option<*mut u8>, String> {
    if !value.is_null()
        && matches!(*value, TAG_ARRAY | TAG_MAP | TAG_RECORD | TAG_SUMNODE)
        && reached_elsewhere(value)
        && SCOPE_STATE.get() != NO_SCOPE
    {
        return decode_shared(value, desc, node, path, in_map);
    }
    decode_value(value, desc, node, path, in_map)
}

unsafe fn decode_value(
    value: *const u8,
    desc: &Desc,
    node: usize,
    path: &mut String,
    in_map: bool,
) -> Result<Option<*mut u8>, String> {
    let _met = crate::deep::met_scope();
    // Held while the value is decoded, for one deep enough to be part of a cycle.
    let mut _open = None;
    if !value.is_null() && matches!(*value, TAG_ARRAY | TAG_MAP | TAG_RECORD | TAG_SUMNODE) && crate::deep::stack_low() {
        if !crate::deep::room() {
            return crate::deep::on_new_stack(|| decode(value, desc, node, path, in_map));
        }
        _open = Some(
            crate::deep::open(tag_payload(value).1 as usize, desc.base as usize + node)
                .ok_or_else(|| format!("value at {} contains itself", path))?,
        );
    }
    // A PACKED record (`TAG_RECORD`: a typed or un-annotated record boxed to `AnyVal`) at ANY level is
    // decoded through its map view, so the numeric conversions (`3` -> `3.0`) and the structural
    // checks run as for wire data, and the result never aliases a differently laid-out struct. An
    // unchanged result is the converted map (an independent copy), not the original record.
    if !value.is_null() && (*value == TAG_RECORD || *value == TAG_SUMNODE) {
        let m = crate::map::dynamic_to_map(value as *const TaggedVal);
        let boxed = alloc_tagged(TAG_MAP, m as u64);
        let r = decode(boxed as *const u8, desc, node, path, in_map);
        let out = match r {
            Ok(None) => Ok(Some(crate::tagged::lin_tagged_clone(boxed as *const u8))),
            other => other,
        };
        crate::tagged::lin_tagged_release(boxed);
        return out;
    }
    let wrapped = desc.u8_at(node) == KIND_CONV;
    let n = unwrap_node(desc, node);
    let cx = Cx { is_mode: false, in_map, strict_int: false, checking: false, plan: std::ptr::null_mut() };
    if !wrapped && !in_map {
        validate(value, desc, n, path, cx)?;
        return Ok(None);
    }
    match desc.u8_at(n) {
        KIND_FLOAT | KIND_INT => {
            validate(value, desc, n, path, cx)?;
            Ok(convert_scalar(value, desc, n))
        }
        KIND_MAP if desc.u8_at(n + 6) != 0 => decode_int_map(value, desc, n, path),
        KIND_MAP => decode_map(value, desc, n, path),
        KIND_ARRAY | KIND_FIXED => decode_array(value, desc, n, path, in_map),
        KIND_OBJECT => decode_object(value, desc, n, path, in_map),
        KIND_UNION => {
            // First structurally-matching variant wins; its decode result is the result.
            let nvariants = desc.u32_at(n + 1) as usize;
            let base_len = path.len();
            for i in 0..nvariants {
                let off = desc.u32_at(n + 5 + i * 4) as usize;
                if selects_variant(value, desc, off) == Some(false) {
                    continue;
                }
                match decode(value, desc, off, path, in_map) {
                    Ok(r) => {
                        path.truncate(base_len);
                        return Ok(r);
                    }
                    Err(_) => path.truncate(base_len),
                }
            }
            Err(format!("value at {} matched none of the expected variants", path))
        }
        _ => {
            validate(value, desc, n, path, cx)?;
            Ok(None)
        }
    }
}

unsafe fn decode_map(
    value: *const u8,
    desc: &Desc,
    n: usize,
    path: &mut String,
) -> Result<Option<*mut u8>, String> {
    let (tag, payload) = tag_payload(value);
    if !string_map_shape(value, false) {
        return Err(format!("expected a string-keyed object at {}", path));
    }
    let val_off = desc.u32_at(n + 1) as usize;
    let needs = desc.u8_at(n + 5) != 0;
    let vcx = Cx { is_mode: false, in_map: true, strict_int: false, checking: false, plan: std::ptr::null_mut() };
    let (src, owned) = if tag == TAG_MAP {
        (payload as *const LinMap, false)
    } else {
        // TAG_RECORD / sum node: materialise ONCE; it is both walked here and, if nothing else
        // changes, handed back as the result.
        (crate::map::dynamic_to_map(value as *const TaggedVal) as *const LinMap, true)
    };
    if src.is_null() {
        return Ok(None);
    }
    if !needs {
        let r = validate_map_values(src, desc, val_off, path, vcx);
        return finish_map(src, owned, std::ptr::null_mut(), r);
    }
    // Fast pass (#188): most maps need no rebuilt value (an `Int64` target over `Int64` values, ...).
    // Walk the slot table directly with no per-entry hash lookup and no path building (the path is
    // only read on error). If every value decodes to "keep the original" the map is returned
    // unchanged; on any error or any value that DOES need conversion, fall through to the ordered
    // walk below, which reports the first bad entry in insertion order and builds the converted map.
    let mut scratch = String::new();
    let mut all_keep = true;
    let fast = crate::map::map_try_for_each_value(src, |v| {
        match decode(v as *const TaggedVal as *const u8, desc, val_off, &mut scratch, true) {
            Ok(None) => Ok(()),
            Ok(Some(b)) => {
                crate::tagged::lin_tagged_release(b);
                all_keep = false;
                Err(())
            }
            Err(_) => Err(()),
        }
    });
    if fast.is_ok() && all_keep {
        return finish_map(src, owned, std::ptr::null_mut(), Ok(()));
    }
    let len = (*src).len as usize;
    let mut out: *mut LinMap = std::ptr::null_mut();
    for i in 0..len {
        let key = crate::map::order_key(src, i) as *mut crate::string::LinString;
        let Some(v) = crate::map::map_value(src, key) else {
            continue;
        };
        let base_len = path.len();
        path.push('.');
        path.push_str((*key).as_str());
        match decode(&v as *const TaggedVal as *const u8, desc, val_off, path, true) {
            Err(e) => return finish_map(src, owned, out, Err(e)),
            Ok(None) => {
                path.truncate(base_len);
                if !out.is_null() {
                    crate::map::map_store(out, key, &v);
                }
            }
            Ok(Some(b)) => {
                path.truncate(base_len);
                if out.is_null() {
                    out = crate::map::lin_map_alloc(len as u32, KEY_KIND_STRING);
                    for j in 0..i {
                        let kj = crate::map::order_key(src, j) as *mut crate::string::LinString;
                        if let Some(vj) = crate::map::map_value(src, kj) {
                            crate::map::map_store(out, kj, &vj);
                        }
                    }
                }
                crate::map::map_store(out, key, b as *const TaggedVal);
                crate::tagged::lin_tagged_release(b);
            }
        }
    }
    finish_map(src, owned, out, Ok(()))
}

/// Validate-only twin of `decode_int_map` (the `is` check, #247): object-shaped, every key a
/// canonical integer allowed by the key type, every value conforming to the value type.
unsafe fn validate_int_map(
    value: *const u8,
    desc: &Desc,
    n: usize,
    path: &mut String,
    cx: Cx,
) -> Result<(), String> {
    let (tag, payload) = tag_payload(value);
    let val_off = desc.u32_at(n + 1) as usize;
    let lo = desc.i128_at(n + 11);
    let hi = desc.i128_at(n + 27);
    let vcx = Cx { in_map: true, ..cx };
    if tag == TAG_MAP {
        let m = payload as *const LinMap;
        if !m.is_null() && (*m).len != 0 && (*m).key_kind != KEY_KIND_STRING {
            let src_unsigned = (*m).key_unsigned();
            for i in 0..(*m).len as usize {
                let bits = crate::map::order_key(m, i);
                let Some(v) = crate::map::map_value_int(m, bits as i64) else {
                    continue;
                };
                let k: i128 = if src_unsigned { bits as i128 } else { (bits as i64) as i128 };
                let base_len = path.len();
                if !cx.is_mode {
                    let _ = write!(path, ".{}", k);
                }
                if !int_key_allowed(desc, n, k, lo, hi) {
                    return refuse!(cx, "key out of range at {}", path);
                }
                validate(&v as *const TaggedVal as *const u8, desc, val_off, path, vcx)?;
                path.truncate(base_len);
            }
            return Ok(());
        }
    }
    if !string_map_shape(value, cx.is_mode) {
        return refuse!(cx, "expected a string-keyed object at {}", path);
    }
    let (src, owned) = if tag == TAG_MAP {
        (payload as *const LinMap, false)
    } else {
        (crate::map::dynamic_to_map(value as *const TaggedVal) as *const LinMap, true)
    };
    let mut result: Result<(), String> = Ok(());
    let len = if src.is_null() { 0 } else { (*src).len as usize };
    for i in 0..len {
        let key = crate::map::order_key(src, i) as *mut crate::string::LinString;
        let Some(v) = crate::map::map_value(src, key) else {
            continue;
        };
        let ks = (*key).as_str();
        let base_len = path.len();
        if !cx.is_mode {
            path.push('.');
        }
        if !cx.is_mode {
            path.push_str(ks);
        }
        let ok = ks.parse::<i128>().ok().filter(|k| k.to_string() == ks);
        match ok {
            None => { result = refuse!(cx, "expected an integer key at {}", path); break; }
            Some(k) if !int_key_allowed(desc, n, k, lo, hi) => {
                result = refuse!(cx, "key out of range at {}", path);
                break;
            }
            Some(_) => {}
        }
        if let Err(e) = validate(&v as *const TaggedVal as *const u8, desc, val_off, path, vcx) {
            result = Err(e);
            break;
        }
        path.truncate(base_len);
    }
    if owned && !src.is_null() {
        crate::map::lin_map_release(src as *mut LinMap);
    }
    result
}

/// Is integer key `k` allowed by the int-keyed map node at `n`? Within `[lo, hi]`, and (for a
/// union of int literals) a member of the explicit literal set after the range header.
unsafe fn int_key_allowed(desc: &Desc, n: usize, k: i128, lo: i128, hi: i128) -> bool {
    if k < lo || k > hi {
        return false;
    }
    let nset = desc.u32_at(n + 43) as usize;
    nset == 0 || (0..nset).any(|i| desc.i128_at(n + 47 + i * 16) == k)
}

/// Decode `value` into an integer-keyed `{ K: T }` map (#247). JSON object keys are strings, so
/// each key is parsed as a canonical decimal integer within `K`'s range (error otherwise) and the
/// result is a freshly built int-keyed `LinMap` (same key kind the map-literal path allocates)
/// whose values are validated/converted against `T`. An already int-keyed source map has only its
/// values validated/converted.
unsafe fn decode_int_map(
    value: *const u8,
    desc: &Desc,
    n: usize,
    path: &mut String,
) -> Result<Option<*mut u8>, String> {
    let (tag, payload) = tag_payload(value);
    let val_off = desc.u32_at(n + 1) as usize;
    let kind_flags = desc.u32_at(n + 7);
    let lo = desc.i128_at(n + 11);
    let hi = desc.i128_at(n + 27);
    let unsigned = kind_flags & crate::map::KEY_FLAG_UNSIGNED != 0;

    // Already an int-keyed map: re-check each key against the target key type (range / literal set,
    // reading the source's own signedness) in INSERTION order, and validate/convert the values.
    if tag == TAG_MAP {
        let m = payload as *const LinMap;
        if !m.is_null() && (*m).len != 0 && (*m).key_kind != KEY_KIND_STRING {
            let src_unsigned = (*m).key_unsigned();
            let out = crate::map::lin_map_alloc((*m).len, kind_flags);
            let mut result: Result<(), String> = Ok(());
            for i in 0..(*m).len as usize {
                let bits = crate::map::order_key(m, i);
                let Some(v) = crate::map::map_value_int(m, bits as i64) else {
                    continue;
                };
                let k: i128 = if src_unsigned { bits as i128 } else { (bits as i64) as i128 };
                let base_len = path.len();
                let _ = write!(path, ".{}", k);
                if !int_key_allowed(desc, n, k, lo, hi) {
                    result = Err(format!("key out of range at {}", path));
                    break;
                }
                let key_i = if unsigned { (k as u64) as i64 } else { k as i64 };
                match decode(&v as *const TaggedVal as *const u8, desc, val_off, path, true) {
                    Err(e) => {
                        result = Err(e);
                        break;
                    }
                    Ok(None) => {
                        path.truncate(base_len);
                        crate::map::map_store_int(out, key_i, &v);
                    }
                    Ok(Some(b)) => {
                        path.truncate(base_len);
                        crate::map::map_store_int(out, key_i, b as *const TaggedVal);
                        crate::tagged::lin_tagged_release(b);
                    }
                }
            }
            return match result {
                Ok(()) => Ok(Some(alloc_tagged(TAG_MAP, out as u64))),
                Err(e) => {
                    crate::map::lin_map_release(out);
                    Err(e)
                }
            };
        }
    }

    if !string_map_shape(value, false) {
        return Err(format!("expected a string-keyed object at {}", path));
    }
    let (src, owned) = if tag == TAG_MAP {
        (payload as *const LinMap, false)
    } else {
        (crate::map::dynamic_to_map(value as *const TaggedVal) as *const LinMap, true)
    };
    let len = if src.is_null() { 0 } else { (*src).len as usize };
    let out = crate::map::lin_map_alloc(len as u32, kind_flags);
    let mut result: Result<(), String> = Ok(());
    for i in 0..len {
        let key = crate::map::order_key(src, i) as *mut crate::string::LinString;
        let Some(v) = crate::map::map_value(src, key) else {
            continue;
        };
        let ks = (*key).as_str();
        let base_len = path.len();
        path.push('.');
        path.push_str(ks);
        let parsed = ks.parse::<i128>().ok().filter(|k| k.to_string() == ks);
        let k = match parsed {
            Some(k) => k,
            None => {
                result = Err(format!("expected an integer key at {}", path));
                break;
            }
        };
        if !int_key_allowed(desc, n, k, lo, hi) {
            result = Err(format!("key out of range at {}", path));
            break;
        }
        let key_i = if unsigned { (k as u64) as i64 } else { k as i64 };
        match decode(&v as *const TaggedVal as *const u8, desc, val_off, path, true) {
            Err(e) => {
                result = Err(e);
                break;
            }
            Ok(None) => {
                path.truncate(base_len);
                crate::map::map_store_int(out, key_i, &v);
            }
            Ok(Some(b)) => {
                path.truncate(base_len);
                crate::map::map_store_int(out, key_i, b as *const TaggedVal);
                crate::tagged::lin_tagged_release(b);
            }
        }
    }
    if owned && !src.is_null() {
        crate::map::lin_map_release(src as *mut LinMap);
    }
    match result {
        Ok(()) => Ok(Some(alloc_tagged(TAG_MAP, out as u64))),
        Err(e) => {
            crate::map::lin_map_release(out);
            Err(e)
        }
    }
}

/// Settle a map decode: release/transfer the materialised source and the partial output.
unsafe fn finish_map(
    src: *const LinMap,
    owned: bool,
    out: *mut LinMap,
    r: Result<(), String>,
) -> Result<Option<*mut u8>, String> {
    if let Err(e) = r {
        if !out.is_null() { crate::map::lin_map_release(out); }
        if owned { crate::map::lin_map_release(src as *mut LinMap); }
        return Err(e);
    }
    if !out.is_null() {
        if owned { crate::map::lin_map_release(src as *mut LinMap); }
        return Ok(Some(alloc_tagged(TAG_MAP, out as u64)));
    }
    if owned {
        // Nothing converted: the materialised map IS the result (a record must never leak out
        // typed as a map).
        return Ok(Some(alloc_tagged(TAG_MAP, src as u64)));
    }
    Ok(None)
}

/// The flat-array element tag of a numeric target node.
unsafe fn flat_tag(desc: &Desc, node: usize) -> Option<u8> {
    let elem = unwrap_node(desc, node);
    match desc.u8_at(elem) {
        KIND_FLOAT => Some(if desc.u8_at(elem + 1) == 4 { TAG_FLOAT32 } else { TAG_FLOAT64 }),
        KIND_INT => Some(int_elem_tag(desc.u8_at(elem + 1), desc.u8_at(elem + 2) != 0)),
        _ => None,
    }
}

unsafe fn decode_array(
    value: *const u8,
    desc: &Desc,
    n: usize,
    path: &mut String,
    in_map: bool,
) -> Result<Option<*mut u8>, String> {
    let (tag, _) = tag_payload(value);
    let fixed = desc.u8_at(n) == KIND_FIXED;
    if tag != TAG_ARRAY {
        return Err(if fixed {
            format!("expected a fixed-length array at {}", path)
        } else {
            format!("expected an array at {}", path)
        });
    }
    let arr = lin_unbox_ptr(value) as *const LinArray;
    let len = if arr.is_null() { 0 } else { lin_array_length(arr) };
    if fixed {
        let count = desc.u32_at(n + 1) as i64;
        if len != count {
            return Err(format!("expected an array of length {} at {}, got length {}", count, path, len));
        }
    }
    // Already the target's flat representation (e.g. an `Int64[]` literal into `Int64[]`): any
    // element is a number of that kind, so validate in one pass and keep the original (zero-copy).
    if !fixed && !in_map && !arr.is_null() {
        if flat_tag(desc, desc.u32_at(n + 1) as usize) == Some((*arr).elem_tag) {
            validate(value, desc, n, path, Cx { is_mode: false, in_map, strict_int: false, checking: false, plan: std::ptr::null_mut() })?;
            return Ok(None);
        }
    }
    let mut out: *mut LinArray = std::ptr::null_mut();
    for i in 0..len {
        let off = if fixed {
            desc.u32_at(n + 5 + (i as usize) * 4) as usize
        } else {
            desc.u32_at(n + 1) as usize
        };
        let elem = crate::array::lin_array_get_tagged(arr, i);
        let base_len = path.len();
        let _ = write!(path, "[{}]", i);
        let r = decode(elem as *const u8, desc, off, path, in_map);
        match r {
            Err(e) => {
                crate::tagged::lin_tagged_release(elem as *mut u8);
                if !out.is_null() { crate::array::lin_array_release(out); }
                return Err(e);
            }
            Ok(None) => {
                path.truncate(base_len);
                if !out.is_null() {
                    crate::array::lin_push_dyn(out, elem);
                }
            }
            Ok(Some(b)) => {
                path.truncate(base_len);
                if out.is_null() {
                    out = crate::array::lin_array_alloc(len as u64);
                    for j in 0..i {
                        let ej = crate::array::lin_array_get_tagged(arr, j);
                        crate::array::lin_push_dyn(out, ej);
                        crate::tagged::lin_tagged_release(ej as *mut u8);
                    }
                }
                crate::array::lin_push_dyn(out, b as *const TaggedVal);
                crate::tagged::lin_tagged_release(b);
            }
        }
        crate::tagged::lin_tagged_release(elem as *mut u8);
    }
    // A decoded array of numeric scalars (`Float64[]`, `Int32[]`, ...) is read by typed code at the
    // element type's FLAT stride, so hand back the flat representation (#174): a tagged array of
    // converted elements would be read as packed scalars (garbage). Not under a string-keyed map,
    // whose values keep the tagged form.
    // A fixed-length array of one numeric type is packed like the `T[]` it can be viewed as.
    if !in_map {
        let tag = if fixed {
            let position = |i: usize| flat_tag(desc, desc.u32_at(n + 5 + i * 4) as usize);
            let count = desc.u32_at(n + 1) as usize;
            (count > 0).then(|| position(0)).flatten().filter(|t| (1..count).all(|i| position(i) == Some(*t)))
        } else {
            flat_tag(desc, desc.u32_at(n + 1) as usize)
        };
        if let Some(tag) = tag {
            let src = if out.is_null() { arr as *mut LinArray } else { out };
            if !src.is_null() && (*src).elem_tag != tag {
                let flat = crate::array::lin_array_as_flat(src, tag);
                if !out.is_null() { crate::array::lin_array_release(out); }
                return Ok(Some(alloc_tagged(TAG_ARRAY, flat as u64)));
            }
        }
    }
    if out.is_null() { Ok(None) } else { Ok(Some(alloc_tagged(TAG_ARRAY, out as u64))) }
}

unsafe fn decode_object(
    value: *const u8,
    desc: &Desc,
    n: usize,
    path: &mut String,
    in_map: bool,
) -> Result<Option<*mut u8>, String> {
    let (tag, payload) = tag_payload(value);
    let cx = Cx { is_mode: false, in_map, strict_int: false, checking: false, plan: std::ptr::null_mut() };
    if tag != TAG_MAP {
        // A sealed record carries its own statically-correct field representations.
        validate(value, desc, n, path, cx)?;
        return Ok(None);
    }
    let map = payload as *const LinMap;
    let nfields = desc.u32_at(n + 1) as usize;
    let mut cur = n + 5;
    let mut changes: Vec<(&str, *mut u8)> = Vec::new();
    let mut err: Option<String> = None;
    for _ in 0..nfields {
        let klen = desc.u16_at(cur) as usize;
        let key = desc.str_at(cur + 2, klen);
        let nullable = desc.u8_at(cur + 2 + klen) != 0;
        let val_off = desc.u32_at(cur + 2 + klen + 1) as usize;
        cur += 2 + klen + 1 + 4;
        let found = if map.is_null() {
            None
        } else {
            crate::map::map_value_bytes(map, key.as_ptr(), key.len() as u32)
        };
        let field: *const TaggedVal = found.as_ref().map_or(std::ptr::null(), |v| v);
        if field.is_null() || (*field).tag == TAG_NULL {
            // A key present with `null` satisfies an `AnyVal` field (agrees with `is`).
            if nullable || (!field.is_null() && desc.u8_at(val_off) == KIND_JSON) { continue; }
            err = Some(format!("missing required field \"{}\" at {}", key, path));
            break;
        }
        let fv: TaggedVal = *field;
        let base_len = path.len();
        path.push('.');
        path.push_str(key);
        match decode(&fv as *const TaggedVal as *const u8, desc, val_off, path, in_map) {
            Err(e) => { err = Some(e); break; }
            Ok(None) => path.truncate(base_len),
            Ok(Some(b)) => { path.truncate(base_len); changes.push((key, b)); }
        }
    }
    if let Some(e) = err {
        for (_, b) in changes { crate::tagged::lin_tagged_release(b); }
        return Err(e);
    }
    if changes.is_empty() {
        return Ok(None);
    }
    let out = crate::map::lin_map_alloc(if map.is_null() { 0 } else { (*map).len }, KEY_KIND_STRING);
    crate::map::lin_map_merge(out, map);
    for (k, b) in changes {
        crate::map::map_store_bytes(out, k.as_ptr(), k.len() as u32, b as *const TaggedVal);
        crate::tagged::lin_tagged_release(b);
    }
    Ok(Some(alloc_tagged(TAG_MAP, out as u64)))
}

/// Whether a record the descriptor node can decode into (itself or a union member) declares a
/// `type` field.
unsafe fn declares_type_field(desc: &Desc, node: usize, depth: usize) -> bool {
    match desc.u8_at(node) {
        KIND_OBJECT => {
            let mut cur = node + 5;
            for _ in 0..desc.u32_at(node + 1) {
                let klen = desc.u16_at(cur) as usize;
                if desc.str_at(cur + 2, klen) == "type" {
                    return true;
                }
                cur += 2 + klen + 1 + 4;
            }
            false
        }
        KIND_UNION if depth < 8 => (0..desc.u32_at(node + 1) as usize)
            .any(|i| declares_type_field(desc, desc.u32_at(node + 5 + i * 4) as usize, depth + 1)),
        KIND_CONV => declares_type_field(desc, desc.u32_at(node + 1) as usize, depth),
        _ => false,
    }
}

/// Whether `value` is an `Error`: `"type": "error"` with a `String` message.
pub(crate) unsafe fn is_error(value: *const u8) -> bool {
    if !string_map_shape(value, false) || string_map_shape(value, true) {
        return false;
    }
    let (tag, payload) = tag_payload(value);
    if tag == TAG_MAP {
        let field = crate::map::map_value_bytes(payload as *const LinMap, b"message".as_ptr(), 7);
        field.is_some_and(|field| field.tag == TAG_STR)
    } else {
        let key = crate::string::StackStr::new(b"message");
        let field = crate::sealed::lin_record_get_field(payload as *const u8, key.as_ptr());
        let is_string = !field.is_null() && (*(field as *const TaggedVal)).tag == TAG_STR;
        crate::tagged::lin_tagged_release(field);
        is_string
    }
}

/// Whether `fromJson` gives `value` back without reading it: an `Error` is a failed load, not data,
/// unless the target declares the `type` field that would make it data.
pub(crate) unsafe fn passes_through(value: *const u8, desc: &Desc) -> bool {
    !declares_type_field(desc, 0, 0) && is_error(value)
}

/// Decode/validate `value` (an AnyVal `TaggedVal*`) against the schema `desc`. Returns an owned
/// clone of `value` on success (or, for a string-keyed map target, a freshly built map carrying
/// the target's value representation), or a fresh `Error` object on the first mismatch
/// (ADR-004). The input is borrowed (never consumed).
#[no_mangle]
pub unsafe extern "C-unwind" fn lin_from_json(value: *const u8, desc: *const u8) -> *mut u8 {
    let d = Desc { base: desc };
    if passes_through(value, &d) {
        return lin_tagged_clone(value);
    }
    let mut path = String::from("$");
    match decode(value, &d, 0, &mut path, false) {
        Ok(None) => lin_tagged_clone(value),
        Ok(Some(b)) => b,
        Err(_) if is_error(value) => lin_tagged_clone(value),
        Err(msg) => make_decode_error(&msg, &path),
    }
}

/// Deep structural type test for `is <ObjectType>` (ADR-029). Runs the SAME validator the
/// `fromJson` decoder uses (`validate`) against the schema descriptor `desc` and returns
/// `1` when `value` fully conforms to the target type (recursively, with fromJson's number
/// policy), `0` otherwise. The input is borrowed (never cloned/consumed); the descriptor is a
/// static const global. The mismatch error string is discarded (cold path). In `is` mode a
/// string-map target excludes the decode `Error` shape, and numeric leaves (record fields, array
/// elements and map values alike, #148/#207) require the exact representation: nothing converts,
/// so the narrowed binding must already carry the target representation (`in_map: true` is the
/// "strict numerics" flag).
#[no_mangle]
pub unsafe extern "C-unwind" fn lin_matches_schema(value: *const u8, desc: *const u8) -> u8 {
    let mut plan = Plan::default();
    let matched = is_matches(value, desc, &mut plan);
    if matched {
        plan.commit();
    }
    matched as u8
}

/// Whether `value`, which may hold itself, converts to the type of the descriptor `desc`, changing
/// nothing.
pub(crate) unsafe fn fits(value: &crate::tagged::TaggedVal, desc: *const u8) -> bool {
    let _met = crate::deep::met_scope();
    let cx = Cx { is_mode: false, in_map: false, strict_int: true, checking: false, plan: std::ptr::null_mut() };
    validate(value as *const _ as *const u8, &Desc { base: desc }, 0, &mut String::new(), cx).is_ok()
}

/// A copy of `value` with its whole floats made the integers the type of `desc` wants, for a value
/// that [`fits`] only by that conversion. The walk is the decoder's under a map, which reaches every
/// part.
/// The error names the part that is not of the type. [`EndConversion`] closes the store it is part of.
pub(crate) unsafe fn with_whole_floats_converted(
    value: &crate::tagged::TaggedVal,
    desc: *const u8,
) -> Result<Option<*mut u8>, String> {
    let value = value as *const _ as *const u8;
    if SCOPE_STATE.get() == NO_SCOPE {
        SCOPE_STATE.set(IN_SCOPE);
    }
    decode(value, &Desc { base: desc }, 0, &mut "$".to_string(), true)
}

/// The copies the conversion under way has made of the values it can reach twice, by value and node.
/// A value shared by two holders is then shared by their copies, and one that holds itself gets a copy
/// that does.
struct Converted {
    /// Held so that the address in the key stays its own.
    _source: crate::shape::Owned,
    /// The copy, or `None` when the value serves as it is; while it is being made, the empty container
    /// given to whatever reached the value again.
    copy: Option<crate::shape::Owned>,
    done: bool,
}

const NO_SCOPE: u8 = 0;
/// In a conversion that has not met a shared value yet, so has no table.
const IN_SCOPE: u8 = 1;
const SCOPE_WITH_COPIES: u8 = 2;

thread_local! {
    /// Which of the three states above the thread is in: all a store that shares nothing touches.
    static SCOPE_STATE: std::cell::Cell<u8> = const { std::cell::Cell::new(NO_SCOPE) };
    static COPIES: std::cell::RefCell<Option<std::collections::HashMap<(u64, usize), Converted>>> =
        const { std::cell::RefCell::new(None) };
}

/// Forget the copies of the store that has just ended. A store that converted nothing pays only for the
/// test.
pub(crate) struct EndConversion;

impl Drop for EndConversion {
    #[inline(always)]
    fn drop(&mut self) {
        if SCOPE_STATE.get() != NO_SCOPE {
            forget_copies();
        }
    }
}

#[cold]
#[inline(never)]
fn forget_copies() {
    if SCOPE_STATE.replace(NO_SCOPE) == SCOPE_WITH_COPIES {
        // Taken out first: releasing the copies must not find the table borrowed.
        drop(COPIES.take());
    }
}

unsafe fn held(value: *const u8) -> crate::shape::Owned {
    let value = *(value as *const TaggedVal);
    crate::tagged::retain_tagged_payload_pub(&value);
    crate::shape::Owned(value)
}

unsafe fn boxed(value: &crate::shape::Owned) -> *mut u8 {
    crate::tagged::retain_tagged_payload_pub(&value.0);
    alloc_tagged(value.0.tag, value.0.payload)
}

/// [`decode`] for a value the conversion may reach again.
#[inline(never)]
unsafe fn decode_shared(
    value: *const u8,
    desc: &Desc,
    node: usize,
    path: &mut String,
    in_map: bool,
) -> Result<Option<*mut u8>, String> {
    let (tag, payload) = tag_payload(value);
    let key = (payload as u64, desc.base as usize + node);
    SCOPE_STATE.set(SCOPE_WITH_COPIES);
    let met = COPIES.with_borrow_mut(|copies| {
        let copies = copies.get_or_insert_with(Default::default);
        let Some(met) = copies.get_mut(&key) else {
            copies.insert(key, Converted { _source: held(value), copy: None, done: false });
            return None;
        };
        if !met.done && met.copy.is_none() {
            let empty = if tag == TAG_ARRAY {
                crate::shape::Owned::new(TAG_ARRAY, crate::array::lin_array_alloc(4) as u64)
            } else {
                let map = crate::map::lin_map_alloc_mixed(0, crate::map::KEY_KIND_STRING);
                crate::shape::Owned::new(TAG_MAP, map as u64)
            };
            met.copy = Some(empty);
        }
        Some(met.copy.as_ref().map(|copy| boxed(copy)))
    });
    if let Some(copy) = met {
        return Ok(copy);
    }
    let result = decode_value(value, desc, node, path, in_map);
    let copy = result.inspect_err(|_| {
        // Copies made on the way may hold a container that is now never filled.
        let dropped = COPIES.with_borrow_mut(|copies| copies.as_mut().map(std::mem::take));
        drop(dropped);
    })?;
    let placeholder = COPIES.with_borrow_mut(|copies| copies.as_mut()?.get_mut(&key)?.copy.take());
    let copy = match (placeholder, copy) {
        (None, copy) => copy,
        (Some(empty), Some(made)) if *made == empty.0.tag && matches!(*made, TAG_ARRAY | TAG_MAP) => {
            // Those already holding the empty container are given the contents made.
            let from = lin_unbox_ptr(made as *const u8);
            let to = empty.0.payload as *mut u8;
            if empty.0.tag == TAG_ARRAY {
                swap_contents(from as *mut LinArray, to as *mut LinArray, |a| std::ptr::addr_of_mut!((*a).refcount));
            } else {
                swap_contents(from as *mut LinMap, to as *mut LinMap, |m| std::ptr::addr_of_mut!((*m).refcount));
            }
            crate::tagged::lin_tagged_release(made);
            Some(boxed(&empty))
        }
        (Some(_), made) => {
            if let Some(made) = made {
                crate::tagged::lin_tagged_release(made);
            }
            return Err(format!("value at {} contains itself", path));
        }
    };
    COPIES.with_borrow_mut(|copies| {
        if let Some(met) = copies.as_mut().and_then(|copies| copies.get_mut(&key)) {
            met.copy = copy.map(|copy| held(copy));
            met.done = true;
        }
    });
    Ok(copy)
}

/// Exchange two containers' contents, each keeping its own reference count.
unsafe fn swap_contents<T>(a: *mut T, b: *mut T, refcount: impl Fn(*mut T) -> *mut u32) {
    std::ptr::swap_nonoverlapping(a, b, 1);
    std::ptr::swap(refcount(a), refcount(b));
}

/// Whether `value` passes `is` for the node at `node`, changing nothing.
pub(crate) unsafe fn is_test(value: *const u8, desc: &Desc, node: usize) -> bool {
    let _met = crate::deep::met_scope();
    let cx = Cx { is_mode: true, in_map: true, strict_int: false, checking: false, plan: std::ptr::null_mut() };
    validate(value, desc, node, &mut String::new(), cx).is_ok()
}

/// Whether `value` passes `is` for the type of the descriptor `desc`, changing nothing.
pub(crate) unsafe fn holds(value: &crate::tagged::TaggedVal, desc: *const u8) -> bool {
    is_test(value as *const _ as *const u8, &Desc { base: desc }, 0)
}

unsafe fn is_matches(value: *const u8, desc: *const u8, plan: &mut Plan) -> bool {
    let _met = crate::deep::met_scope();
    let d = Desc { base: desc };
    let mut p = String::new();
    let cx = Cx { is_mode: true, in_map: true, strict_int: false, checking: false, plan };
    validate(value, &d, 0, &mut p, cx).is_ok() && !plan.conflicts()
}

thread_local! {
    /// The lists owed by the parts of a compound pattern tested so far.
    static DEFERRED: std::cell::RefCell<Plan> = std::cell::RefCell::new(Plan::default());
}

/// `lin_matches_schema` for one part of a compound pattern: nothing changes until the whole pattern
/// matches and calls `lin_narrow_commit`.
#[no_mangle]
pub unsafe extern "C-unwind" fn lin_matches_schema_deferred(value: *const u8, desc: *const u8) -> u8 {
    DEFERRED.with(|plan| is_matches(value, desc, &mut plan.borrow_mut()) as u8)
}

pub(crate) unsafe fn settle_deferred(matched: bool) {
    let mut plan = DEFERRED.with(|plan| plan.take());
    if matched && !plan.conflicts() {
        plan.commit();
    }
}

thread_local! {
    static WHOLE_FLOAT: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

/// Whether the last check of an `AnyVal` accepted a float where an integer is wanted, which the
/// conversion that follows it has to make an integer.
pub(crate) fn take_whole_float() -> bool {
    WHOLE_FLOAT.with(|seen| seen.replace(false))
}

/// Fault unless the `AnyVal` in `value` has the shape of the descriptor `desc`, naming the path of
/// the first part that does not. A value of the wrong kind altogether is left to the conversion's own
/// check where it has one (`lin_anyval_expect`).
#[no_mangle]
pub unsafe extern "C-unwind" fn lin_anyval_check(value: *const u8, desc: *const u8, expected: *const crate::string::LinString) {
    let _met = crate::deep::met_scope();
    let desc = Desc { base: desc };
    let kind = desc.u8_at(unwrap_node(&desc, 0));
    let (tag, _) = tag_payload(value);
    if matches!(kind, KIND_ARRAY | KIND_FIXED) && tag != TAG_ARRAY {
        return;
    }
    let cx = Cx { is_mode: false, in_map: false, strict_int: true, checking: true, plan: std::ptr::null_mut() };
    take_whole_float();
    let mut path = String::from("$");
    if let Err(problem) = validate(value, &desc, 0, &mut path, cx) {
        drop(path);
        crate::fault::runtime_fault_named(expected, |name| {
            format!("Runtime error: an AnyVal value used as {name} is wrong: {problem} (check it with `match v is {name}` first)")
        });
    }
}
