/// JSON parsing and serialization for Lin runtime.
use crate::string::LinString;
use crate::array::{LinArray, lin_array_alloc};
use crate::tagged::{TaggedVal, TAG_NULL, TAG_BOOL, TAG_INT32, TAG_INT64, TAG_FLOAT64, TAG_STR, TAG_ARRAY, TAG_MAP, TAG_RECORD, alloc_tagged};
use crate::fs::{make_string, make_error_tagged, resolve_lin_str};
use crate::sealed::{
    SEALED_HEADER,
    NKIND_INT32, NKIND_INT64, NKIND_FLOAT64, NKIND_BOOL, NKIND_STRING, NKIND_ARRAY, NKIND_SEALED, NKIND_MAP,
    KIND_STRING, KIND_ARRAY, KIND_SEALED, KIND_MAP,
};
use std::sync::{Mutex, OnceLock};
use std::borrow::Borrow;
use std::cell::RefCell;
use std::collections::HashMap;
use std::hash::{BuildHasher, Hash, Hasher};

// --------------------------------------------------------------------------
// Descriptor interning cache
//
// Each distinct sequence of (field name, nkind, nested named_desc pointer) maps to ONE immortal pair
// of (heap_desc, named_desc) blobs. A record's descriptor is also its field order, so parsed data
// that lists one set of keys in many orders would leak a pair for each: a key set gets descriptors
// for its first `ORDERS_PER_KEY_SET` orders only, and further orders none.
// --------------------------------------------------------------------------

const ORDERS_PER_KEY_SET: usize = 64;

#[derive(Default)]
struct DescCache {
    /// By the hash of the field sequence; each pair is compared against its named blob.
    shapes: HashMap<u64, Vec<(usize, usize)>>,
    /// By the hash of the key set, the hashes of the orders that have descriptors.
    orders: HashMap<u64, Vec<u64>>,
}

static NAMED_DESC_CACHE: OnceLock<Mutex<DescCache>> = OnceLock::new();

fn desc_cache() -> &'static Mutex<DescCache> {
    NAMED_DESC_CACHE.get_or_init(Default::default)
}

/// A shape this thread has built a record of, held so that the next one needs neither the lock nor
/// the layout. The descriptors and the names in them are immortal.
struct Recent {
    heap_desc: *const u8,
    named_desc: *const u8,
    total_size: usize,
    rows: Box<[Row]>,
}

struct Row {
    name: &'static str,
    nkind: u32,
    nested: *const u8,
    offset: u32,
}

const RECENT: usize = 16;

thread_local! {
    static RECENT_SHAPES: RefCell<[Option<Recent>; RECENT]> = const { RefCell::new([const { None }; RECENT]) };
}

/// The nkind of the slot a parsed value takes, and the named descriptor of a nested record.
#[inline]
unsafe fn slot_of(value: &TaggedVal) -> (u32, *const u8) {
    let nkind = match value.tag {
        TAG_BOOL => NKIND_BOOL,
        TAG_INT32 => NKIND_INT32,
        TAG_INT64 => NKIND_INT64,
        TAG_FLOAT64 => NKIND_FLOAT64,
        TAG_ARRAY => NKIND_ARRAY,
        TAG_RECORD => NKIND_SEALED,
        TAG_MAP => NKIND_MAP,
        // A `null` is a null pointer in an 8-byte slot, which reads back as `null`.
        _ => NKIND_STRING,
    };
    let nested = if nkind == NKIND_SEALED {
        *((value.payload as *const u8).add(16) as *const *const u8)
    } else {
        std::ptr::null()
    };
    (nkind, nested)
}

#[inline]
unsafe fn store_slot(slot: *mut u8, nkind: u32, value: &TaggedVal) {
    match nkind {
        NKIND_BOOL => *slot = value.payload as u8,
        NKIND_INT32 => *(slot as *mut i32) = value.payload as i32,
        NKIND_INT64 => *(slot as *mut i64) = value.payload as i64,
        NKIND_FLOAT64 => *(slot as *mut f64) = f64::from_bits(value.payload),
        _ => *(slot as *mut u64) = if value.tag == TAG_NULL { 0 } else { value.payload },
    }
}

unsafe fn describes(named_desc: *const u8, fields: &[(&str, u32, *const u8)]) -> bool {
    if (named_desc as *const u32).read_unaligned() as usize != fields.len() {
        return false;
    }
    let mut at = 8;
    fields.iter().all(|&(name, nkind, nested)| {
        let (_, row_nkind, row_nested, row_name, next) = crate::sealed::read_named_field(named_desc, at);
        at = next;
        row_name == name && row_nkind == nkind && row_nested == nested
    })
}

// --------------------------------------------------------------------------
// Helper: field slot size in bytes for a given nkind
// --------------------------------------------------------------------------

fn nkind_slot_size(nkind: u32) -> usize {
    match nkind {
        NKIND_BOOL => 1,
        NKIND_INT32 => 4,
        // INT64, FLOAT64, and all heap kinds (STRING, ARRAY, SEALED, MAP) → 8-byte slot
        _ => 8,
    }
}

fn compute_layout(fields: &[(&str, u32)]) -> (Vec<usize>, usize) {
    let slots: Vec<(&str, u64)> = fields.iter().map(|&(name, nkind)| (name, nkind_slot_size(nkind) as u64)).collect();
    let (offsets, total) = lin_common::layout::place_fields(SEALED_HEADER as u64, &slots);
    (offsets.into_iter().map(|o| o as usize).collect(), total as usize)
}

// --------------------------------------------------------------------------
// Build (and intern) descriptor blobs for a given field schema.
//
// `field_schema`: slice of (name, nkind, nested_named_desc_ptr) — one per field.
// Returns (heap_desc_ptr, named_desc_ptr) — both immortal (leaked, process-lifetime).
// heap_desc_ptr may be null if there are no heap fields.
// --------------------------------------------------------------------------

unsafe fn get_or_build_descriptors(
    field_schema: &[(&str, u32, *const u8)],
) -> Option<(*const u8, *const u8)> {
    let mut shape = crate::string::FastBuildHasher::default().build_hasher();
    for &(name, nkind, nested) in field_schema {
        (name, nkind, nested as usize).hash(&mut shape);
    }
    let shape = shape.finish();

    // The lock is held while building, so that one shape has one descriptor.
    let mut cache = desc_cache().lock().unwrap();
    let known = cache.shapes.get(&shape).into_iter().flatten();
    if let Some(&(hp, np)) = known.into_iter().find(|pair| describes(pair.1 as *const u8, field_schema)) {
        return Some((hp as *const u8, np as *const u8));
    }
    let hash = |name: &str| crate::string::FastBuildHasher::default().hash_one(name);
    let key_set = field_schema.iter().fold(field_schema.len() as u64, |set, f| set.wrapping_add(hash(f.0)));
    let order = field_schema.iter().fold(0u64, |order, f| (order ^ hash(f.0)).wrapping_mul(0x9E37_79B9_7F4A_7C15));
    let orders = cache.orders.entry(key_set).or_default();
    if !orders.contains(&order) {
        if orders.len() == ORDERS_PER_KEY_SET {
            return None;
        }
        orders.push(order);
    }

    // Not cached — build the blobs.
    let slots: Vec<(&str, u32)> = field_schema.iter().map(|(name, nk, _)| (*name, *nk)).collect();
    let (offsets, _total_size) = compute_layout(&slots);

    // ----- Named descriptor blob -----
    // Layout: [ u32 field_count | u32 pad | NamedField * count ]
    // NamedField = [ u32 byte_offset | u32 nkind | u64 nested_named_desc_ptr |
    //                LinString{ rc | len | hash | name_bytes } | pad-to-8 ]
    // The 8-byte header + per-row pad-to-8 keep every `nested_named_desc_ptr` 8-byte aligned, matching
    // `Codegen::sealed_named_descriptor` so the same byte-walking readers handle both. (Codegen needs
    // it for macOS ld64; here it just keeps the layout identical so `read_named_field` agrees.)
    let mut named_blob: Vec<u8> = Vec::new();
    named_blob.extend_from_slice(&(field_schema.len() as u32).to_le_bytes());
    named_blob.extend_from_slice(&0u32.to_le_bytes());                    // header pad → 8-byte header
    for (i, (name, nkind, nested)) in field_schema.iter().enumerate() {
        crate::sealed::push_named_row(&mut named_blob, offsets[i] as u32, *nkind, *nested as u64, name);
    }
    crate::sealed::index_named_rows(&mut named_blob);
    let named_ptr: *const u8 = crate::sealed::leak_descriptor(named_blob).as_ptr();

    // ----- Heap descriptor blob -----
    // Layout: [ u32 count | { u32 byte_offset, u32 kind } * count ]
    // Only heap fields are listed (STRING, ARRAY, SEALED — not scalars or BOOL).
    let mut heap_fields: Vec<(u32, u32)> = Vec::new();
    for (i, (_, nkind, _)) in field_schema.iter().enumerate() {
        let kind = match *nkind {
            NKIND_STRING => KIND_STRING,
            NKIND_ARRAY  => KIND_ARRAY,
            NKIND_SEALED => KIND_SEALED,
            NKIND_MAP => KIND_MAP,
            // scalars and BOOL need no heap descriptor entry
            _ => continue,
        };
        heap_fields.push((offsets[i] as u32, kind));
    }
    let heap_ptr: *const u8 = if heap_fields.is_empty() {
        std::ptr::null()
    } else {
        let mut heap_blob: Vec<u8> = Vec::new();
        heap_blob.extend_from_slice(&(heap_fields.len() as u32).to_le_bytes());
        for (off, kind) in &heap_fields {
            heap_blob.extend_from_slice(&off.to_le_bytes());
            heap_blob.extend_from_slice(&kind.to_le_bytes());
        }
        Box::leak(heap_blob.into_boxed_slice()).as_ptr()
    };

    cache.shapes.entry(shape).or_default().push((heap_ptr as usize, named_ptr as usize));
    Some((heap_ptr, named_ptr))
}

// --------------------------------------------------------------------------
// Build a fresh sealed struct for a parsed object.
// --------------------------------------------------------------------------

/// The tag and owned (rc = 1) payload of a parsed object with the fields `entries`, in their order:
/// a sealed record, or a map when the key set has no descriptor left for this order. The names are
/// distinct, and each value's reference passes to the object.
pub(crate) unsafe fn object_from_entries<K: AsRef<str>, V: Borrow<TaggedVal>>(entries: &[(K, V)]) -> (u8, u64) {
    // Only picks the slot: a shape is taken from it when every name and type is the same.
    let at = entries.iter().fold(entries.len(), |at, (name, value)| {
        at.wrapping_mul(31) ^ name.as_ref().len() ^ ((value.borrow().tag as usize) << 3)
    }) % RECENT;
    RECENT_SHAPES.with_borrow_mut(|recent| {
        let known = recent[at].as_ref().is_some_and(|shape| {
            shape.rows.len() == entries.len()
                && shape.rows.iter().zip(entries).all(|(row, (name, value))| {
                    let (nkind, nested) = slot_of(value.borrow());
                    row.nkind == nkind && row.nested == nested && row.name == name.as_ref()
                })
        });
        if !known {
            let Some(shape) = shape_of(entries) else {
                return (TAG_MAP, map_from_entries(entries) as u64);
            };
            recent[at] = Some(shape);
        }
        let shape = recent[at].as_ref().unwrap_unchecked();
        let sptr = crate::sealed::lin_sealed_alloc(shape.total_size, shape.heap_desc, shape.named_desc);
        for (row, (_, value)) in shape.rows.iter().zip(entries) {
            store_slot(sptr.add(row.offset as usize), row.nkind, value.borrow());
        }
        (TAG_RECORD, sptr as u64)
    })
}

/// The interned descriptors of the shape of `entries`, or `None` when it gets none.
unsafe fn shape_of<K: AsRef<str>, V: Borrow<TaggedVal>>(entries: &[(K, V)]) -> Option<Recent> {
    let field_schema: Vec<(&str, u32, *const u8)> = entries
        .iter()
        .map(|(name, value)| {
            let (nkind, nested) = slot_of(value.borrow());
            (name.as_ref(), nkind, nested)
        })
        .collect();
    let (heap_desc, named_desc) = get_or_build_descriptors(&field_schema)?;
    let slots: Vec<(&str, u32)> = field_schema.iter().map(|&(name, nkind, _)| (name, nkind)).collect();
    let (_, total_size) = compute_layout(&slots);
    let mut at = 8;
    let rows = (0..field_schema.len())
        .map(|_| {
            let (offset, nkind, nested, name, next) = crate::sealed::read_named_field(named_desc, at);
            at = next;
            Row { name, nkind, nested, offset }
        })
        .collect();
    Some(Recent { heap_desc, named_desc, total_size, rows })
}

unsafe fn map_from_entries<K: AsRef<str>, V: Borrow<TaggedVal>>(entries: &[(K, V)]) -> *mut crate::map::LinMap {
    let map = crate::map::lin_map_alloc(entries.len() as u32, crate::map::KEY_KIND_STRING);
    for (name, value) in entries {
        let key = make_string(name.as_ref()) as *mut LinString;
        crate::map::lin_map_set(map, key, value.borrow());
        crate::string::lin_string_release(key);
        crate::tagged::release_tagged_payload_pub(value.borrow());
    }
    map
}

/// Convert a serde_json Value to a TaggedVal*.
/// Build an owned (rc=1) tagged `LinArray` from a JSON array.
///
/// Each element comes back from `json_to_tagged` as a fresh `TaggedVal*` box that owns its payload.
/// `lin_array_push_tagged` copies the 16-byte value into the slot and takes over the payload's +1,
/// but it does not free the box shell. So the shell is freed here, and only the shell (#500: it used
/// to leak one 16-byte box per element). `lin_tagged_free_box` is null-safe, so a JSON `null`
/// element (a null box, stored as TAG_NULL) needs no special case.
unsafe fn json_array_to_lin_array(arr: &[serde_json::Value]) -> *mut LinArray {
    let la = lin_array_alloc(arr.len().max(4) as u64);
    for item in arr {
        let tv_ptr = json_to_tagged(item);
        crate::array::lin_array_push_tagged(la, tv_ptr);
        crate::tagged::lin_tagged_free_box(tv_ptr);
    }
    la
}

pub unsafe fn json_to_tagged(val: &serde_json::Value) -> *mut u8 {
    match val {
        serde_json::Value::Null => std::ptr::null_mut(),
        serde_json::Value::Bool(b) => alloc_tagged(TAG_BOOL, *b as u64),
        serde_json::Value::Number(n) => {
            if let Some(i) = n.as_i64() {
                if i >= i32::MIN as i64 && i <= i32::MAX as i64 {
                    alloc_tagged(TAG_INT32, i as i64 as u64)
                } else {
                    alloc_tagged(TAG_INT64, i as u64)
                }
            } else if let Some(f) = n.as_f64() {
                alloc_tagged(TAG_FLOAT64, f.to_bits())
            } else {
                std::ptr::null_mut()
            }
        }
        serde_json::Value::String(s) => {
            let ls = make_string(s);
            alloc_tagged(TAG_STR, ls as u64)
        }
        serde_json::Value::Array(arr) => {
            let la = json_array_to_lin_array(arr);
            alloc_tagged(TAG_ARRAY, la as u64)
        }
        serde_json::Value::Object(map) => {
            let entries: Vec<(&str, TaggedVal)> = map
                .iter()
                .map(|(name, value)| {
                    let boxed = json_to_tagged(value);
                    let owned = if boxed.is_null() {
                        std::mem::zeroed()
                    } else {
                        std::ptr::read(boxed as *const TaggedVal)
                    };
                    crate::tagged::lin_tagged_free_box(boxed);
                    (name.as_str(), owned)
                })
                .collect();
            // The box takes over the object's one reference.
            let (tag, payload) = object_from_entries(&entries);
            alloc_tagged(tag, payload)
        }
    }
}

/// Convert a TaggedVal* to a serde_json Value.
pub unsafe fn tagged_to_json(tv: *const u8) -> serde_json::Value {
    use crate::tagged::{TAG_RECORD, TAG_SUMNODE};
    if !tv.is_null() {
        let t = tv as *const TaggedVal;
        if matches!((*t).tag, TAG_ARRAY | TAG_MAP | TAG_RECORD | TAG_SUMNODE) {
            return crate::deep::walk_into((*t).payload as usize, crate::deep::JSON, || json_value(tv));
        }
    }
    json_value(tv)
}

unsafe fn json_value(tv: *const u8) -> serde_json::Value {
    if tv.is_null() {
        return serde_json::Value::Null;
    }
    let t = tv as *const TaggedVal;
    let tag = (*t).tag;
    let payload = (*t).payload;
    match tag {
        TAG_NULL => serde_json::Value::Null,
        TAG_BOOL => serde_json::Value::Bool(payload != 0),
        TAG_INT32 => serde_json::json!(payload as i32),
        TAG_INT64 => serde_json::json!(payload as i64),
        crate::tagged::TAG_UINT64 => serde_json::json!(payload),
        TAG_FLOAT64 => serde_json::json!(f64::from_bits(payload)),
        // Float32 (boxed scalar or flat-array element): shortest f32 round-trip decimal, never null.
        crate::tagged::TAG_FLOAT32 => serde_json::json!(crate::string::f32_display_f64(f32::from_bits(payload as u32))),
        TAG_STR => {
            let s = payload as *const LinString;
            let slice = std::slice::from_raw_parts((*s).data.as_ptr(), (*s).len as usize);
            let str_val = std::str::from_utf8_unchecked(slice);
            serde_json::Value::String(str_val.to_owned())
        }
        TAG_ARRAY => {
            let arr = payload as *const LinArray;
            let len = (*arr).len as usize;
            let mut vec = Vec::with_capacity(len);
            for i in 0..len as i64 {
                let elem = crate::array::lin_array_get_tagged(arr, i);
                vec.push(tagged_to_json(elem as *const u8));
                if !elem.is_null() { crate::tagged::lin_tagged_release(elem as *mut u8); }
            }
            serde_json::Value::Array(vec)
        }
        TAG_MAP => {
            // Phase 2: non-sealed open objects are now backed by LinMap (TAG_MAP).
            // Iterate in insertion order so toJson preserves key order.
            let smap = crate::json_serialize::map_entries(payload as *const crate::map::LinMap)
                .into_iter()
                .map(|(key, val)| (key.into_owned(), tagged_to_json(&val as *const TaggedVal as *const u8)))
                .collect();
            serde_json::Value::Object(smap)
        }
        crate::tagged::TAG_RECORD => {
            // Walk the descriptor directly — no intermediate LinMap.
            let sealed = (*t).payload as *const u8;
            if sealed.is_null() { return serde_json::Value::Null; }
            let named_desc = *((sealed.add(16)) as *const *const u8);
            let mut smap = serde_json::Map::new();
            crate::sealed::record_walk_fields(named_desc, |name_bytes, offset, nkind, nested| {
                let key_str = std::str::from_utf8_unchecked(name_bytes).to_owned();
                let boxed = crate::sealed::box_field_value(sealed, offset, nkind, nested);
                let val = tagged_to_json(boxed as *const u8);
                if !boxed.is_null() { crate::tagged::lin_tagged_release(boxed); }
                smap.insert(key_str, val);
            });
            serde_json::Value::Object(smap)
        }
        crate::tagged::TAG_SUMNODE => {
            let m = crate::map::dynamic_to_map(t);
            let tmp = TaggedVal { tag: TAG_MAP, _pad: [0; 7], payload: m as u64 };
            let v = tagged_to_json(&tmp as *const TaggedVal as *const u8);
            crate::map::lin_map_release(m);
            v
        }
        _ => serde_json::Value::Null,
    }
}

/// Parse a JSON string into a TaggedVal*. Returns error object on failure.
/// s may be a bare LinString* or a TaggedVal*(Str).
#[no_mangle]
pub unsafe extern "C-unwind" fn lin_parse_json(s: *const u8) -> *mut u8 {
    let src = match resolve_lin_str(s) {
        Some(s) => s,
        None => return make_error_tagged("invalid UTF-8"),
    };
    parse_json_document(&src)
}

/// Write a TaggedVal* as JSON to a file. path may be LinString* or TaggedVal*(Str).
#[no_mangle]
pub unsafe extern "C-unwind" fn lin_fs_write_json(path: *const u8, val: *const u8) -> *mut u8 {
    let path_str = match resolve_lin_str(path) {
        Some(s) => s,
        None => return make_error_tagged("invalid path"),
    };
    let serialized = crate::json_serialize::to_bytes(val, true);
    match std::fs::write(&path_str, &serialized) {
        Ok(_) => std::ptr::null_mut(),
        Err(e) => make_error_tagged(&crate::fs::path_error(&path_str, e)),
    }
}

/// Write a TaggedVal* as compact (single-line) JSON to a file.
#[no_mangle]
pub unsafe extern "C-unwind" fn lin_fs_write_json_compact(path: *const u8, val: *const u8) -> *mut u8 {
    let path_str = match resolve_lin_str(path) {
        Some(s) => s,
        None => return make_error_tagged("invalid path"),
    };
    let serialized = crate::json_serialize::to_bytes(val, false);
    match std::fs::write(&path_str, &serialized) {
        Ok(_) => std::ptr::null_mut(),
        Err(e) => make_error_tagged(&crate::fs::path_error(&path_str, e)),
    }
}

/// Read a file and parse it as JSON. path may be LinString* or TaggedVal*(Str).
#[no_mangle]
pub unsafe extern "C-unwind" fn lin_fs_read_json(path: *const u8) -> *mut u8 {
    let path_str = match resolve_lin_str(path) {
        Some(s) => s,
        None => return make_error_tagged("invalid path"),
    };
    match crate::out_of_memory::recoverable(|| std::fs::read_to_string(&path_str)) {
        Ok(content) => parse_json_document(&content),
        Err(e) => make_error_tagged(&crate::fs::path_error(&path_str, e)),
    }
}

/// A file's text as `readJson` gives it: the parsed value, or an `Error`.
pub(crate) unsafe fn parse_json_document(content: &str) -> *mut u8 {
    match crate::json_typed::parse_dynamic(content) {
        Ok(value) => value,
        Err(e) => make_error_tagged(&e.to_string()),
    }
}

// --------------------------------------------------------------------------
// Unit tests: exercise the TAG_RECORD path from json_to_tagged.
// --------------------------------------------------------------------------

#[cfg(test)]
mod fromjson_record_tests {
    use super::*;
    use crate::tagged::{TAG_RECORD, TAG_STR, TAG_INT32, TAG_ARRAY};

    // Helper: create a LinString key and look up a field in a TAG_RECORD box.
    // Returns an OWNED TaggedVal* box (caller must lin_tagged_release).
    unsafe fn record_get(tv_ptr: *mut u8, key: &str) -> *mut u8 {
        let k = crate::string::lin_string_from_bytes(key.as_ptr(), key.len());
        let sealed = (*(tv_ptr as *const TaggedVal)).payload as *const u8;
        let result = crate::sealed::lin_record_get_field(sealed, k);
        crate::string::lin_string_release(k);
        result
    }

    // ── TAG_RECORD tag ──────────────────────────────────────────────────────

    #[test]
    fn parse_simple_object_is_tag_record() {
        unsafe {
            let v: serde_json::Value = serde_json::from_str(r#"{"x":1,"name":"a"}"#).unwrap();
            let tv_ptr = json_to_tagged(&v);
            assert!(!tv_ptr.is_null(), "json_to_tagged returned null for an object");
            let tag = (*(tv_ptr as *const TaggedVal)).tag;
            assert_eq!(tag, TAG_RECORD, "object must produce TAG_RECORD (not TAG_OBJECT)");
            // RC contract: json_object_to_sealed returns rc=1 (the TaggedVal's owned +1).
            let sptr = (*(tv_ptr as *const TaggedVal)).payload as *const u8;
            assert_eq!(*(sptr as *const u32), 1, "sealed struct rc must be 1 (owned by the box)");
            crate::tagged::lin_tagged_release(tv_ptr);
        }
    }

    // ── Scalar field reads ──────────────────────────────────────────────────

    #[test]
    fn parse_object_int_field() {
        unsafe {
            let v: serde_json::Value = serde_json::from_str(r#"{"x":42}"#).unwrap();
            let tv_ptr = json_to_tagged(&v);
            let field = record_get(tv_ptr, "x");
            assert!(!field.is_null(), "field 'x' must be found");
            let ftv = field as *const TaggedVal;
            assert_eq!((*ftv).tag, TAG_INT32);
            assert_eq!((*ftv).payload as i32, 42);
            crate::tagged::lin_tagged_release(field);
            crate::tagged::lin_tagged_release(tv_ptr);
        }
    }

    #[test]
    fn parse_object_string_field() {
        unsafe {
            let v: serde_json::Value = serde_json::from_str(r#"{"name":"hello"}"#).unwrap();
            let tv_ptr = json_to_tagged(&v);
            let field = record_get(tv_ptr, "name");
            assert!(!field.is_null());
            let ftv = field as *const TaggedVal;
            assert_eq!((*ftv).tag, TAG_STR);
            let s = (*ftv).payload as *const crate::string::LinString;
            assert_eq!((*s).as_str(), "hello");
            crate::tagged::lin_tagged_release(field);
            crate::tagged::lin_tagged_release(tv_ptr);
        }
    }

    // ── Nested object ───────────────────────────────────────────────────────

    #[test]
    fn parse_nested_object_accessible() {
        unsafe {
            let v: serde_json::Value = serde_json::from_str(r#"{"p":{"q":2}}"#).unwrap();
            let tv_ptr = json_to_tagged(&v);

            // Get field "p" — Stage 3: lin_record_get_field for NKIND_SEALED returns TAG_RECORD
            // (lazy, no materialization). Previously TAG_MAP; now TAG_RECORD.
            let p_box = record_get(tv_ptr, "p");
            assert!(!p_box.is_null(), "nested field 'p' must be accessible");
            let p_tag = (*(p_box as *const TaggedVal)).tag;
            assert_eq!(p_tag, crate::tagged::TAG_RECORD, "nested sealed field must return TAG_RECORD (lazy)");

            // Access ["q"] from the nested sealed struct via lin_record_get_field.
            let nested_sealed = (*(p_box as *const TaggedVal)).payload as *const u8;
            let k = crate::string::lin_string_from_bytes(b"q".as_ptr(), 1);
            let q_box = crate::sealed::lin_record_get_field(nested_sealed, k);
            assert!(!q_box.is_null());
            let q_tv = q_box as *const TaggedVal;
            assert_eq!((*q_tv).tag, crate::tagged::TAG_INT32);
            assert_eq!((*q_tv).payload as i32, 2);
            crate::string::lin_string_release(k);
            crate::tagged::lin_tagged_release(q_box);

            crate::tagged::lin_tagged_release(p_box);
            crate::tagged::lin_tagged_release(tv_ptr);
        }
    }

    // ── Array field ──────────────────────────────────────────────────────────

    #[test]
    fn parse_object_with_array_field() {
        unsafe {
            let v: serde_json::Value = serde_json::from_str(r#"{"nums":[10,20,30]}"#).unwrap();
            let tv_ptr = json_to_tagged(&v);
            let field = record_get(tv_ptr, "nums");
            assert!(!field.is_null());
            let ftv = field as *const TaggedVal;
            assert_eq!((*ftv).tag, TAG_ARRAY);
            let arr = (*ftv).payload as *const LinArray;
            assert_eq!((*arr).len, 3);
            crate::tagged::lin_tagged_release(field);
            crate::tagged::lin_tagged_release(tv_ptr);
        }
    }

    // ── tagged_to_json round-trip ────────────────────────────────────────────

    #[test]
    fn tagged_to_json_roundtrip_object() {
        unsafe {
            let v: serde_json::Value = serde_json::from_str(r#"{"x":1,"name":"a"}"#).unwrap();
            let tv_ptr = json_to_tagged(&v);
            let back = tagged_to_json(tv_ptr as *const u8);
            match &back {
                serde_json::Value::Object(m) => {
                    assert_eq!(m.get("x"), Some(&serde_json::Value::Number(1.into())));
                    assert_eq!(m.get("name"), Some(&serde_json::Value::String("a".to_owned())));
                }
                other => panic!("expected JSON object, got {:?}", other),
            }
            crate::tagged::lin_tagged_release(tv_ptr);
        }
    }

    // ── Descriptor interning: same shape → same descriptor pointer ───────────

    #[test]
    fn same_shape_reuses_descriptors() {
        unsafe {
            let v1: serde_json::Value = serde_json::from_str(r#"{"x":1}"#).unwrap();
            let v2: serde_json::Value = serde_json::from_str(r#"{"x":99}"#).unwrap();
            let tv1 = json_to_tagged(&v1);
            let tv2 = json_to_tagged(&v2);
            let s1 = (*(tv1 as *const TaggedVal)).payload as *const u8;
            let s2 = (*(tv2 as *const TaggedVal)).payload as *const u8;
            // Both structs must share the same named_desc pointer (descriptor interning).
            let nd1 = *((s1.add(16)) as *const *const u8);
            let nd2 = *((s2.add(16)) as *const *const u8);
            assert_eq!(nd1, nd2, "same field shape must share a named_desc pointer");
            crate::tagged::lin_tagged_release(tv1);
            crate::tagged::lin_tagged_release(tv2);
        }
    }

    // ── RC balance: TAG_RECORD release walks heap fields without double-free ──

    #[test]
    fn tagged_release_heap_field_rc_balanced() {
        unsafe {
            // Parse an object with a string field.
            // After json_object_to_sealed: struct rc=1 (TaggedVal owns it via alloc_tagged direct).
            // After lin_record_get_field(NKIND_STRING): the struct's string slot is RETAINED (+1),
            // so the returned box + the struct slot both own the string.
            // After lin_tagged_release(field): string rc back to 1 (only struct owns it).
            // After lin_tagged_release(tv_ptr): struct rc→0 → heap_desc walk releases string (rc→0).
            let v: serde_json::Value = serde_json::from_str(r#"{"s":"world"}"#).unwrap();
            let tv_ptr = json_to_tagged(&v);
            assert_eq!((*(tv_ptr as *const TaggedVal)).tag, TAG_RECORD);
            let sptr = (*(tv_ptr as *const TaggedVal)).payload as *const u8;
            // rc=1: the box is the sole owner.
            assert_eq!(*(sptr as *const u32), 1);

            let field = record_get(tv_ptr, "s");
            assert!(!field.is_null());
            // lin_record_get_field retained the string: struct slot keeps its +1, field box adds +1.
            let str_ptr = (*(field as *const TaggedVal)).payload as *const crate::string::LinString;
            assert_eq!((*str_ptr).refcount, 2, "string must be retained by lin_record_get_field");

            crate::tagged::lin_tagged_release(field);
            assert_eq!((*str_ptr).refcount, 1, "after field release, string rc must be 1");

            // Release the outer box: rc=1→0 → heap_desc walk releases the string (rc→0, freed).
            crate::tagged::lin_tagged_release(tv_ptr);
            // No assertion here — just "didn't crash" proves the walk fired without double-free.
        }
    }
}

#[cfg(test)]
mod recent_shape_tests {
    use super::*;

    unsafe fn text(document: &str) -> String {
        let value = parse_json_document(document);
        let json = crate::string::lin_to_json(value as *const TaggedVal);
        let out = (*json).as_str().to_owned();
        crate::string::lin_string_release(json);
        crate::tagged::lin_tagged_release(value);
        out
    }

    /// Objects with the same names and different types, and more shapes than a thread holds, keep
    /// their own types and key order on every thread.
    #[test]
    fn shapes_are_not_mixed() {
        let types = ["1", "3000000000", "1.5", "true", "\"s\"", "null", "[1]", "{\"a\":1}", "{\"a\":1.5}"];
        let mut documents = Vec::new();
        for (i, first) in types.iter().enumerate() {
            let second = types[(i + 4) % types.len()];
            documents.push(format!("{{\"x\":{first},\"y\":{second}}}"));
            documents.push(format!("{{\"y\":{second},\"x\":{first}}}"));
            documents.push(format!("{{\"n\":{{\"x\":{first}}},\"y\":{second}}}"));
        }
        for n in 0..40 {
            documents.push(format!("{{\"k{n}\":{n},\"v\":\"{n}\"}}"));
        }
        let all = format!("[{}]", documents.join(","));
        let threads: Vec<_> = (0..4)
            .map(|t| {
                let (all, documents) = (all.clone(), documents.clone());
                std::thread::spawn(move || unsafe {
                    for _ in 0..20 {
                        for document in documents.iter().skip(t).step_by(t + 1) {
                            assert_eq!(&text(document), document);
                        }
                        assert_eq!(text(&all), all);
                    }
                })
            })
            .collect();
        for thread in threads {
            thread.join().unwrap();
        }
    }
}
