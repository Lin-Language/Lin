//! The set behind `unique`: values are hashed and compared where they are.
//!
//! Two values are the same when `==` says so (`lin_tagged_eq`): numbers by value whatever their
//! type, lists element by element, records and maps by their entries. NaN equals nothing.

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
    /// Each NaN equals nothing, so each is given a hash of its own.
    nans: u64,
}

impl KeySet {
    /// Add `value`, unless an equal one is there. True when it was added.
    pub(crate) unsafe fn add_distinct(&mut self, value: TaggedVal) -> bool {
        if self.entries.len() * 2 >= self.table.len() {
            self.rehash_larger();
        }
        let hash = key_hash(&value, &mut self.nans);
        let mask = self.table.len() - 1;
        let mut slot = (hash >> 32) as usize & mask;
        while self.table[slot] != 0 {
            let (other_hash, other) = &self.entries[self.table[slot] as usize - 1];
            if *other_hash == hash && values_equal_tagged(other, &value) {
                return false;
            }
            slot = (slot + 1) & mask;
        }
        self.entries.push((hash, value));
        self.table[slot] = self.entries.len() as u32;
        true
    }

    fn rehash_larger(&mut self) {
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

unsafe fn values_equal_tagged(a: &TaggedVal, b: &TaggedVal) -> bool {
    lin_tagged_eq(a as *const TaggedVal as *const u8, b as *const TaggedVal as *const u8) != 0
}

fn mix(a: u64, b: u64) -> u64 {
    (a.rotate_left(23) ^ b).wrapping_mul(0x9E37_79B9_7F4A_7C15)
}

/// A hash under which values `==` calls equal agree.
unsafe fn key_hash(value: &TaggedVal, nans: &mut u64) -> u64 {
    let payload = value.payload;
    match value.tag {
        TAG_NULL => mix(1, 0),
        TAG_BOOL => mix(2, payload),
        // Numbers of different types compare as `f64`; adding zero turns -0.0 into 0.0.
        TAG_INT32 | TAG_INT64 | TAG_UINT64 | TAG_FLOAT32 | TAG_FLOAT64 => {
            let number = tagged_as_f64(value.tag, payload) + 0.0;
            if number.is_nan() {
                *nans += 1;
                mix(4, *nans)
            } else {
                mix(3, number.to_bits())
            }
        }
        TAG_STR => {
            let string = payload as *const LinString;
            let word = if string.is_null() { 0 } else { LinString::get_or_init_hash(string) };
            mix(5, word)
        }
        TAG_ARRAY => {
            let list = payload as *const LinArray;
            let len = if list.is_null() { 0 } else { (*list).len as usize };
            crate::deep::walk_into_if(crate::deep::array_nests(list), list as usize, crate::deep::HASH, || {
                (0..len).fold(mix(6, len as u64), |hash, i| {
                    mix(hash, key_hash(&Element::read_element(list, i).value, nans))
                })
            })
        }
        TAG_MAP | TAG_RECORD | TAG_SUMNODE => {
            let nests = crate::deep::nests(value.tag, payload as usize);
            crate::deep::walk_into_if(nests, payload as usize, crate::deep::HASH, || {
                let object = Object::read_entries(value);
                // A sum, so that the order of the entries does not show.
                let entries = object.entries.iter().fold(0u64, |sum, (name, value)| {
                    sum.wrapping_add(mix(string_hash_word(name), key_hash(value, nans)))
                });
                mix(7, entries)
            })
        }
        tag => mix(8 + tag as u64, payload),
    }
}

/// An element of a list as a value, holding the box a packed record list makes for it.
pub(crate) struct Element {
    pub(crate) value: TaggedVal,
    boxed: *mut u8,
}

impl Element {
    pub(crate) unsafe fn read_element(list: *const LinArray, i: usize) -> Element {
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

unsafe fn str_bytes<'a>(string: *const LinString) -> &'a [u8] {
    if string.is_null() { &[] } else { (*string).as_str().as_bytes() }
}

/// The entries of a record, map or sum node, whichever holds them.
struct Object {
    entries: Vec<(Vec<u8>, TaggedVal)>,
    boxes: Vec<*mut u8>,
    materialised: *mut LinMap,
}

impl Object {
    unsafe fn read_entries(value: &TaggedVal) -> Object {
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
                object.add_map_entries(object.materialised);
            }
            _ => object.add_map_entries(pointer as *const LinMap),
        }
        object
    }

    unsafe fn add_map_entries(&mut self, map: *const LinMap) {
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
