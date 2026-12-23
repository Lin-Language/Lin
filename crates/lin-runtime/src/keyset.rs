//! The set behind `unique`: values are hashed and compared where they are.
//!
//! Two values are the same when they have the same kind and the same content. Numbers of different
//! types differ (`Float32` and `Float64` are one kind), a record equals the map with its entries,
//! and NaN matches NaN.

use crate::array::{array_elem_as_tagged, lin_array_get_tagged, LinArray, SEALED_ARRAY_TAG, SEALED_PTR_ARRAY_TAG};
use crate::map::LinMap;
use crate::string::{string_hash_word, LinString};
use crate::tagged::*;

/// A set of borrowed values: each must outlive the set.
#[derive(Default)]
pub(crate) struct KeySet {
    /// Index into `entries` plus one, zero for a free slot. The length is a power of two.
    table: Vec<u32>,
    entries: Vec<(u64, TaggedVal)>,
}

impl KeySet {
    /// Add `value`, unless an equal one is there. True when it was added.
    pub(crate) unsafe fn insert(&mut self, value: TaggedVal) -> bool {
        if self.entries.len() * 2 >= self.table.len() {
            self.grow();
        }
        let hash = key_hash(&value);
        let mask = self.table.len() - 1;
        let mut slot = (hash >> 32) as usize & mask;
        while self.table[slot] != 0 {
            let (other_hash, other) = &self.entries[self.table[slot] as usize - 1];
            if *other_hash == hash && key_eq(other, &value) {
                return false;
            }
            slot = (slot + 1) & mask;
        }
        self.entries.push((hash, value));
        self.table[slot] = self.entries.len() as u32;
        true
    }

    fn grow(&mut self) {
        let size = (self.table.len() * 2).max(16);
        self.table = vec![0; size];
        for (index, (hash, _)) in self.entries.iter().enumerate() {
            let mut slot = (hash >> 32) as usize & (size - 1);
            while self.table[slot] != 0 {
                slot = (slot + 1) & (size - 1);
            }
            self.table[slot] = index as u32 + 1;
        }
    }
}

#[derive(PartialEq, Clone, Copy)]
enum Kind {
    Null,
    Bool,
    Int32,
    Int64,
    UInt64,
    Float,
    Str,
    List,
    Object,
    Other(u8),
}

fn kind(tag: u8) -> Kind {
    match tag {
        TAG_NULL => Kind::Null,
        TAG_BOOL => Kind::Bool,
        TAG_INT32 => Kind::Int32,
        TAG_INT64 => Kind::Int64,
        TAG_UINT64 => Kind::UInt64,
        TAG_FLOAT32 | TAG_FLOAT64 => Kind::Float,
        TAG_STR => Kind::Str,
        TAG_ARRAY => Kind::List,
        TAG_MAP | TAG_RECORD | TAG_SUMNODE => Kind::Object,
        other => Kind::Other(other),
    }
}

/// The bits two floats share exactly when they are the same key.
fn float_bits(value: &TaggedVal) -> u64 {
    let float = if value.tag == TAG_FLOAT32 {
        f32::from_bits(value.payload as u32) as f64
    } else {
        f64::from_bits(value.payload)
    };
    if float.is_nan() { f64::NAN.to_bits() } else { float.to_bits() }
}

fn mix(a: u64, b: u64) -> u64 {
    (a.rotate_left(23) ^ b).wrapping_mul(0x9E37_79B9_7F4A_7C15)
}

unsafe fn str_bytes<'a>(string: *const LinString) -> &'a [u8] {
    if string.is_null() { &[] } else { (*string).as_str().as_bytes() }
}

unsafe fn key_hash(value: &TaggedVal) -> u64 {
    let payload = value.payload;
    match kind(value.tag) {
        Kind::Null => mix(1, 0),
        Kind::Bool => mix(2, (payload != 0) as u64),
        Kind::Int32 => mix(3, payload as u32 as u64),
        Kind::Int64 => mix(4, payload),
        Kind::UInt64 => mix(5, payload),
        Kind::Float => mix(6, float_bits(value)),
        Kind::Str => {
            let string = payload as *const LinString;
            let word = if string.is_null() { 0 } else { LinString::get_or_init_hash(string) };
            mix(7, word)
        }
        Kind::List => {
            let list = payload as *const LinArray;
            let len = if list.is_null() { 0 } else { (*list).len as usize };
            (0..len).fold(mix(8, len as u64), |hash, i| mix(hash, key_hash(&Element::of(list, i).value)))
        }
        Kind::Object => {
            let object = Object::of(value);
            // A sum, so that the order of the entries does not show.
            let entries = object.entries.iter().fold(0u64, |sum, (name, value)| {
                sum.wrapping_add(mix(string_hash_word(name), key_hash(value)))
            });
            mix(9, entries)
        }
        Kind::Other(tag) => mix(10 + tag as u64, payload),
    }
}

unsafe fn key_eq(a: &TaggedVal, b: &TaggedVal) -> bool {
    if kind(a.tag) != kind(b.tag) {
        return false;
    }
    match kind(a.tag) {
        Kind::Null => true,
        Kind::Bool => (a.payload != 0) == (b.payload != 0),
        Kind::Int32 => a.payload as u32 == b.payload as u32,
        Kind::Int64 | Kind::UInt64 | Kind::Other(_) => a.payload == b.payload,
        Kind::Float => float_bits(a) == float_bits(b),
        Kind::Str => {
            a.payload == b.payload || str_bytes(a.payload as *const LinString) == str_bytes(b.payload as *const LinString)
        }
        Kind::List => {
            if a.payload == b.payload {
                return true;
            }
            let (a, b) = (a.payload as *const LinArray, b.payload as *const LinArray);
            let len = |list: *const LinArray| if list.is_null() { 0 } else { (*list).len as usize };
            len(a) == len(b) && (0..len(a)).all(|i| key_eq(&Element::of(a, i).value, &Element::of(b, i).value))
        }
        Kind::Object => {
            let (mut a, mut b) = (Object::of(a), Object::of(b));
            a.entries.sort_by(|x, y| x.0.cmp(&y.0));
            b.entries.sort_by(|x, y| x.0.cmp(&y.0));
            a.entries.len() == b.entries.len()
                && a.entries.iter().zip(&b.entries).all(|(x, y)| x.0 == y.0 && key_eq(&x.1, &y.1))
        }
    }
}

/// An element of a list as a value, holding the box a packed record list makes for it.
pub(crate) struct Element {
    pub(crate) value: TaggedVal,
    boxed: *mut u8,
}

impl Element {
    pub(crate) unsafe fn of(list: *const LinArray, i: usize) -> Element {
        if matches!((*list).elem_tag, SEALED_ARRAY_TAG | SEALED_PTR_ARRAY_TAG) {
            let boxed = lin_array_get_tagged(list, i as i64) as *mut u8;
            let value = if boxed.is_null() { std::mem::zeroed() } else { *(boxed as *const TaggedVal) };
            Element { value, boxed }
        } else {
            Element { value: array_elem_as_tagged(list, i), boxed: std::ptr::null_mut() }
        }
    }
}

impl Drop for Element {
    fn drop(&mut self) {
        if !self.boxed.is_null() {
            unsafe { lin_tagged_release(self.boxed) };
        }
    }
}

/// The entries of a record, map or sum node, whichever holds them.
struct Object {
    entries: Vec<(Vec<u8>, TaggedVal)>,
    boxes: Vec<*mut u8>,
    materialised: *mut LinMap,
}

impl Object {
    unsafe fn of(value: &TaggedVal) -> Object {
        let mut object = Object { entries: Vec::new(), boxes: Vec::new(), materialised: std::ptr::null_mut() };
        let pointer = value.payload as *mut u8;
        if pointer.is_null() {
            return object;
        }
        match value.tag {
            TAG_RECORD => {
                let named_desc = *((pointer.add(16)) as *const *const u8);
                crate::sealed::record_walk_fields(named_desc, |name, offset, nkind, nested| {
                    let boxed = crate::sealed::box_field_value(pointer, offset, nkind, nested);
                    let field = if boxed.is_null() { std::mem::zeroed() } else { *(boxed as *const TaggedVal) };
                    object.entries.push((name.to_vec(), field));
                    object.boxes.push(boxed);
                });
            }
            TAG_SUMNODE => {
                object.materialised = crate::sumnode::lin_sumnode_materialize(pointer) as *mut LinMap;
                object.add_map(object.materialised);
            }
            _ => object.add_map(pointer as *const LinMap),
        }
        object
    }

    unsafe fn add_map(&mut self, map: *const LinMap) {
        if map.is_null() {
            return;
        }
        let int_keys = matches!((*map).key_kind, crate::map::KEY_KIND_INT | crate::map::KEY_KIND_DENSE);
        crate::map::map_for_each_slot(map, |key, value| {
            let name = if int_keys {
                crate::map::fmt_int_map_key(map, key).into_bytes()
            } else {
                str_bytes(key as *const LinString).to_vec()
            };
            self.entries.push((name, value));
        });
    }
}

impl Drop for Object {
    fn drop(&mut self) {
        for &boxed in &self.boxes {
            if !boxed.is_null() {
                unsafe { lin_tagged_release(boxed) };
            }
        }
        if !self.materialised.is_null() {
            unsafe { crate::map::lin_map_release(self.materialised) };
        }
    }
}
