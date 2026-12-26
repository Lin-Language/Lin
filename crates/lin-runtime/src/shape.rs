//! Stores through an `AnyVal` name (issue #1082). A container viewed as `AnyVal` remembers the
//! [`Shape`] of its elements, and a value stored into it is checked against that shape and, when its
//! representation differs, converted to the one typed readers expect.
//!
//! A list is converted in place only from tagged to packed and only when no other thread can see it
//! (the rule `is` follows, see `narrow`); otherwise the container takes a converted copy.

use std::sync::atomic::{AtomicPtr, Ordering};

use lin_common::shape::{self as bits, Shape, Slot};

use crate::array::{LinArray, SEALED_ARRAY_TAG, SEALED_PTR_ARRAY_TAG};
use crate::map::LinMap;
use crate::string::LinString;
use crate::tagged::*;

/// A converted value and the reference it holds, released on drop.
pub(crate) struct Owned(pub(crate) TaggedVal);

impl Owned {
    pub(crate) fn new(tag: u8, payload: u64) -> Owned {
        Owned(TaggedVal { tag, _pad: [0; 7], payload })
    }

    /// The value, with its reference now the caller's.
    pub(crate) fn take(self) -> TaggedVal {
        let value = self.0;
        std::mem::forget(self);
        value
    }
}

impl Drop for Owned {
    fn drop(&mut self) {
        unsafe { release_tagged_payload_pub(&self.0) }
    }
}

/// Why a value cannot be stored.
pub(crate) enum Misfit {
    /// The value is not of the kind expected, or a number it cannot hold; the detail, if any.
    Value(Option<String>),
    /// A field of a record.
    Field(String, Option<String>),
}

impl Misfit {
    /// The fault message for a store into `what` (a list or a map).
    pub(crate) fn fault(self, what: &str) -> ! {
        unsafe { self.fault_at(what, std::ptr::null()) }
    }

    /// [`Self::fault`] at the source location `loc`, null where there is none.
    pub(crate) unsafe fn fault_at(self, what: &str, loc: *const crate::string::LinString) -> ! {
        let message = match self {
            Misfit::Value(detail) => format!(
                "Runtime error: the value stored in the {what} is not of the {what}'s element type{}",
                detail.map(|d| format!(" ({d})")).unwrap_or_default()
            ),
            Misfit::Field(name, detail) => format!(
                "Runtime error: the value written to the record field `{name}` is not of the field's type{}",
                detail.map(|d| format!(" ({d})")).unwrap_or_default()
            ),
        };
        crate::fault::runtime_fault_at(loc, &message)
    }
}

/// `misfit`, saying what the field of `shape` takes and what `value` is where nothing more says so.
fn describe(misfit: Misfit, shape: &Shape, value: &TaggedVal) -> Misfit {
    let Misfit::Value(None) = misfit else { return misfit };
    let taken = if shape.number != 0 {
        type_name(shape.number as u8).to_string()
    } else {
        let kinds = [
            (bits::BOOL, "a Boolean"),
            (bits::NUMBER, "a number"),
            (bits::STRING, "a String"),
            (bits::LIST, "a list"),
            (bits::OBJECT, "a record or map"),
            (bits::FUNCTION, "a function"),
            (bits::NULL, "null"),
        ];
        let taken: Vec<_> = kinds.iter().filter(|(kind, _)| shape.accepts & kind != 0).map(|(_, name)| *name).collect();
        taken.join(" or ")
    };
    let written = match value.tag {
        TAG_NULL => "null",
        TAG_BOOL => "a Boolean",
        TAG_STR => "a String",
        TAG_ARRAY => "a list",
        TAG_FUNCTION => "a function",
        TAG_OBJECT | TAG_MAP | TAG_RECORD | TAG_SUMNODE => "a record or map",
        _ => "a number",
    };
    // A value of the right kind that was still refused differs further in.
    if taken.is_empty() || taken == written {
        return Misfit::Value(None);
    }
    Misfit::Value(Some(format!("it takes {taken}, not {written}")))
}

/// `Ok(None)` when the value can be stored as it is.
pub(crate) type Conformed = Result<Option<Owned>, Misfit>;

fn type_name(tag: u8) -> &'static str {
    match tag {
        TAG_INT8 => "Int8",
        TAG_INT16 => "Int16",
        TAG_INT32 => "Int32",
        TAG_INT64 => "Int64",
        TAG_UINT8 => "UInt8",
        TAG_UINT16 => "UInt16",
        TAG_UINT32 => "UInt32",
        TAG_UINT64 => "UInt64",
        TAG_FLOAT32 => "Float32",
        TAG_FLOAT64 => "Float64",
        TAG_BOOL => "Boolean",
        _ => "value",
    }
}

/// The tag codegen boxes a number of type `number` with.
fn boxed_tag(number: u8) -> u8 {
    match number {
        TAG_INT8 | TAG_INT16 => TAG_INT32,
        TAG_UINT8 | TAG_UINT16 | TAG_UINT32 => TAG_INT64,
        other => other,
    }
}

fn int_range(number: u8) -> Option<(i128, i128)> {
    Some(match number {
        TAG_INT8 => (i8::MIN as i128, i8::MAX as i128),
        TAG_INT16 => (i16::MIN as i128, i16::MAX as i128),
        TAG_INT32 => (i32::MIN as i128, i32::MAX as i128),
        TAG_INT64 => (i64::MIN as i128, i64::MAX as i128),
        TAG_UINT8 => (0, u8::MAX as i128),
        TAG_UINT16 => (0, u16::MAX as i128),
        TAG_UINT32 => (0, u32::MAX as i128),
        TAG_UINT64 => (0, u64::MAX as i128),
        _ => return None,
    })
}

/// The number `value` as the type `number`.
pub(crate) unsafe fn conform_number(number: u8, value: &TaggedVal) -> Conformed {
    let tag = boxed_tag(number);
    let payload = match int_range(number) {
        Some((lo, hi)) => match crate::decode::exact_int(value.tag, value.payload) {
            Some(v) if v >= lo && v <= hi => v as u64,
            _ => {
                return Err(Misfit::Value(Some(format!(
                    "{} cannot hold {}",
                    type_name(number),
                    crate::decode::number_text(value.tag, value.payload)
                ))))
            }
        },
        None if matches!(value.tag, TAG_FLOAT32 | TAG_FLOAT64) => {
            if value.tag == tag {
                return Ok(None);
            }
            let f = tagged_as_f64(value.tag, value.payload);
            float_payload(tag, f)
        }
        None => float_payload(tag, crate::decode::num_as_i128(value.tag, value.payload) as f64),
    };
    Ok((value.tag != tag).then(|| Owned::new(tag, payload)))
}

fn float_payload(tag: u8, f: f64) -> u64 {
    if tag == TAG_FLOAT32 {
        (f as f32).to_bits() as u64
    } else {
        f.to_bits()
    }
}

/// Run one store, after which the copies its conversions shared between their parts are forgotten, also
/// when it faults and the thread carries on.
#[inline(always)]
pub(crate) unsafe fn one_store<R>(store: impl FnOnce() -> R) -> R {
    let _end = crate::decode::EndConversion;
    store()
}

/// Whether `value` is already a number of the one numeric type `shape` accepts.
#[inline(always)]
fn is_the_shapes_number(shape: &Shape, value: &TaggedVal) -> bool {
    value.tag != TAG_NULL && value.tag as u32 == shape.number && shape.accepts & bits::RECURSIVE == 0 && shape.schema.is_null()
}

/// Check `value` against `shape`, converting it where a typed reader needs another representation.
/// The value is borrowed.
#[inline]
pub(crate) unsafe fn conform(shape: *const Shape, value: &TaggedVal) -> Conformed {
    if shape.is_null() || is_the_shapes_number(&*shape, value) {
        return Ok(None);
    }
    if !matches!(value.tag, TAG_ARRAY | TAG_MAP | TAG_RECORD) {
        return conform_level(shape, value);
    }
    crate::deep::walk(|| conform_level(shape, value))
}

unsafe fn conform_level(shape: *const Shape, value: &TaggedVal) -> Conformed {
    let shape = &*shape;
    let kind = match value.tag {
        TAG_NULL => bits::NULL,
        TAG_BOOL => bits::BOOL,
        TAG_INT8 | TAG_INT16 | TAG_INT32 | TAG_INT64 | TAG_UINT8 | TAG_UINT16 | TAG_UINT32 | TAG_UINT64 => bits::INT,
        TAG_FLOAT32 | TAG_FLOAT64 => bits::FLOAT,
        TAG_STR => bits::STRING,
        TAG_ARRAY => bits::LIST,
        TAG_OBJECT | TAG_MAP | TAG_RECORD | TAG_SUMNODE => bits::OBJECT,
        TAG_FUNCTION => bits::FUNCTION,
        _ => return Ok(None),
    };
    if shape.accepts & kind == 0 {
        return Err(Misfit::Value(None));
    }
    if shape.accepts & bits::RECURSIVE != 0 {
        let known = value.tag == TAG_RECORD
            && !shape.own.is_null()
            && *((value.payload as *const u8).add(16) as *const *const u8) == shape.own;
        if known || crate::decode::fits(value, shape.schema) {
            return Ok(None);
        }
        // A recursive type has no nested shape to convert by, so the descriptor converts the value.
        let converted = match crate::decode::with_whole_floats_converted(value, shape.schema) {
            Ok(Some(converted)) => converted,
            Ok(None) => return Err(Misfit::Value(None)),
            Err(wrong) => return Err(Misfit::Value(Some(wrong))),
        };
        let taken = *(converted as *const TaggedVal);
        lin_tagged_free_box(converted);
        return Ok(Some(Owned(taken)));
    }
    // A union of several records: the value must be one of them.
    if value.tag != TAG_SUMNODE && !shape.schema.is_null() && !crate::decode::holds(value, shape.schema) {
        return Err(Misfit::Value(None));
    }
    match kind {
        bits::INT | bits::FLOAT if shape.number != 0 => conform_number(shape.number as u8, value),
        bits::LIST => conform_list(shape.list, value.payload as *mut LinArray),
        bits::OBJECT => match value.tag {
            TAG_RECORD if !shape.record.is_null() => conform_record(shape.record, value),
            TAG_MAP if !shape.map.is_null() => conform_map(shape.map, value.payload as *mut LinMap),
            TAG_MAP if !shape.record.is_null() => conform_record(shape.record, value),
            TAG_MAP if !shape.slots.is_null() => conform_map_record(shape, value.payload as *mut LinMap),
            TAG_RECORD if !shape.map.is_null() => {
                // A record literal stored where a map is expected.
                let map = crate::map::dynamic_to_map(value);
                let owned = Owned::new(TAG_MAP, map as u64);
                Ok(Some(conform_map(shape.map, map)?.unwrap_or(owned)))
            }
            _ => Ok(None),
        },
        _ => Ok(None),
    }
}

/// The element tag of the packed buffer a typed list of `element` is, or `None` for a tagged list: one
/// of numbers is packed, a `Boolean[]` is not.
pub(crate) fn packed_tag(element: &Shape) -> Option<u8> {
    (element.number != 0 && element.accepts & !bits::LITERAL == bits::NUMBER).then_some(element.number as u8)
}

pub(crate) fn is_record_list(element: &Shape) -> bool {
    element.accepts == bits::OBJECT && !element.record.is_null() && element.map.is_null()
}

/// Whether `element`'s values are containers that take a shape of their own.
fn holds_shaped(element: &Shape) -> bool {
    unsafe {
        (!element.list.is_null() && packed_tag(&*element.list).is_none() && !is_record_list(&*element.list))
            || !element.map.is_null()
            || is_map_record(element)
    }
}

/// Whether `shape` is that of a record held as a map, which states its identity and nothing else.
fn is_map_record(shape: &Shape) -> bool {
    shape.accepts & bits::OBJECT != 0
        && shape.record.is_null()
        && shape.map.is_null()
        && shape.list.is_null()
        && shape.id != 0
}

unsafe fn declare_record(map: *mut LinMap, shape: *const Shape) {
    if !crate::string::rc_is_frozen(crate::string::rc_peek(&(*map).refcount))
        && (*map).read_only & crate::map::MAP_READ_ONLY == 0
    {
        let marked = shape.map_addr(|a| a | DECLARED_RECORD) as *mut Shape;
        if (*map).shape.compare_exchange(std::ptr::null_mut(), marked, Ordering::Relaxed, Ordering::Relaxed).is_ok() {
            stamp_fields(&*shape, map);
        }
    }
}

/// The declared slots of a tuple or of a record held as a map.
unsafe fn slots_of<'a>(shape: &Shape) -> &'a [Slot] {
    if shape.slots.is_null() || (*shape.slots).count == 0 {
        return &[];
    }
    std::slice::from_raw_parts((*shape.slots).slots, (*shape.slots).count)
}

/// Whether the containers in a value of type `shape` take a shape of their own.
unsafe fn takes_stamp(shape: *const Shape) -> bool {
    !shape.is_null() && (!(*shape).list.is_null() || !(*shape).map.is_null() || !(*shape).slots.is_null())
}

unsafe fn stamp_fields(shape: &Shape, map: *mut LinMap) {
    for slot in slots_of(shape) {
        if takes_stamp(slot.shape) {
            if let Some(value) = crate::map::map_value(map, slot.key as *const LinString) {
                stamp_value(slot.shape, &value);
            }
        }
    }
}

/// The misfit of `value` stored into the field `slot`.
unsafe fn slot_misfit(slot: &Slot, value: &TaggedVal, misfit: Misfit) -> Misfit {
    let misfit = match slot.shape.as_ref() {
        Some(shape) => describe(misfit, shape, value),
        None => misfit,
    };
    field_misfit(slot.key, misfit)
}

/// The misfit of a value stored into the field named `key`.
unsafe fn field_misfit(key: *const u8, misfit: Misfit) -> Misfit {
    match misfit {
        Misfit::Value(detail) => Misfit::Field((*(key as *const LinString)).as_str().to_string(), detail),
        field => field,
    }
}

/// Check the fields of `map` against a record held as a map that declares `shape`.
unsafe fn conform_map_record(shape: &Shape, map: *mut LinMap) -> Conformed {
    if map.is_null() || declared_record(map) == shape.id {
        return Ok(None);
    }
    for slot in slots_of(shape) {
        let value = crate::map::map_value(map, slot.key as *const LinString)
            .unwrap_or(TaggedVal { tag: TAG_NULL, _pad: [0; 7], payload: 0 });
        conform(slot.shape, &value).map_err(|e| slot_misfit(slot, &value, e))?;
    }
    Ok(None)
}

/// Store through an `AnyVal` name into a record held as a map: the value is checked against the
/// field's declared type. Returns false, storing nothing, when the map is no declared record or the
/// record has no such field.
unsafe fn record_store(map: *mut LinMap, key: *mut LinString, value: *const TaggedVal) -> bool {
    if map.is_null() || key.is_null() {
        return false;
    }
    let shape = (*map).shape.load(Ordering::Relaxed);
    if shape.addr() & DECLARED_RECORD == 0 {
        return false;
    }
    let shape = &*shape.map_addr(|a| a & !DECLARED_RECORD);
    let name = (*key).as_str();
    let Some(slot) = slots_of(shape).iter().find(|s| (*(s.key as *const LinString)).as_str() == name) else {
        return false;
    };
    let null = TaggedVal { tag: TAG_NULL, _pad: [0; 7], payload: 0 };
    let value = if value.is_null() { &null } else { &*value };
    let converted = one_store(|| conform(slot.shape, value)).unwrap_or_else(|e| slot_misfit(slot, value, e).fault("record"));
    let stored = converted.as_ref().map_or(value, |c| &c.0);
    if takes_stamp(slot.shape) {
        stamp_value(slot.shape, stored);
    }
    crate::map::map_store(map, key, stored);
    true
}

/// [`record_store`] for the keyed store of an `AnyVal`; 1 when it stored the value.
#[no_mangle]
pub unsafe extern "C-unwind" fn lin_record_store(map: *mut LinMap, key: *mut LinString, value: *const TaggedVal) -> u8 {
    record_store(map, key, value) as u8
}

/// [`record_store`] under the decimal text of an integer key.
pub(crate) unsafe fn record_store_int(map: *mut LinMap, idx: i64, value: *const TaggedVal) -> bool {
    let text = idx.to_string();
    let key = crate::string::lin_string_from_bytes(text.as_ptr(), text.len());
    let stored = record_store(map, key, value);
    crate::string::lin_string_release(key);
    stored
}

unsafe fn is_record_array(arr: *const LinArray) -> bool {
    matches!((*arr).elem_tag, SEALED_ARRAY_TAG | SEALED_PTR_ARRAY_TAG)
}

/// Whether the storage of `arr` may be changed: it is neither frozen, a read-only copy, nor
/// visible to another thread.
unsafe fn may_repack(arr: *const LinArray) -> bool {
    !crate::string::rc_is_frozen(crate::string::rc_peek(&(*arr).refcount))
        && (*arr)._pad3[1] == 0
        && (*arr)._pad3[2] & !crate::array::FIXED_LENGTH == 0
}

unsafe fn list_slot<'a>(arr: *const LinArray) -> &'a AtomicPtr<Shape> {
    &*(std::ptr::addr_of!((*arr).elem_named_desc) as *const AtomicPtr<Shape>)
}

/// The element shape of a tagged list, or null.
pub(crate) unsafe fn list_shape(arr: *const LinArray) -> *const Shape {
    if (*arr).elem_tag != 0xFF {
        return std::ptr::null();
    }
    list_slot(arr).load(Ordering::Relaxed)
}

/// Whether `arr` was a `String[]` when it was first viewed as `AnyVal`.
pub(crate) unsafe fn holds_only_strings(arr: *const LinArray) -> bool {
    let shape = list_shape(arr);
    !shape.is_null() && (*shape).accepts & !bits::LITERAL == bits::STRING
}

/// Forget what the lists and maps of a freshly copied `value` were declared to hold.
pub(crate) unsafe fn clear_shapes(value: &TaggedVal, depth: u32) {
    if depth > 32 || value.payload == 0 {
        return;
    }
    match value.tag {
        TAG_ARRAY => {
            let arr = value.payload as *const LinArray;
            if (*arr).elem_tag != 0xFF {
                return;
            }
            list_slot(arr).store(std::ptr::null_mut(), Ordering::Relaxed);
            for i in 0..(*arr).len as usize {
                clear_shapes(&*((*arr).data.add(i) as *const TaggedVal), depth + 1);
            }
        }
        TAG_MAP => {
            let map = value.payload as *const LinMap;
            (*map).shape.store(std::ptr::null_mut(), Ordering::Relaxed);
            crate::map::map_try_for_each_value(map, |v| -> Result<(), ()> {
                clear_shapes(v, depth + 1);
                Ok(())
            })
            .ok();
        }
        _ => {}
    }
}

/// Remember the element shape of a tagged list. The first shape stays: a later, wider view of the
/// same list must not loosen it. A frozen or read-only list takes no stores and may be rodata.
unsafe fn set_list_shape(arr: *mut LinArray, shape: *const Shape) {
    // A list of one-byte flags keeps it for when it is empty and becomes a tagged list.
    if matches!((*arr).elem_tag, 0xFF | crate::tagged::TAG_BOOL)
        && list_slot(arr).load(Ordering::Relaxed).is_null()
        && !crate::string::rc_is_frozen(crate::string::rc_peek(&(*arr).refcount))
        && (*arr)._pad3[2] & !crate::array::FIXED_LENGTH == 0
    {
        list_slot(arr).store(shape as *mut Shape, Ordering::Relaxed);
    }
}

/// Marks the shape slot of a map that holds a record's declared type rather than a value shape.
const DECLARED_RECORD: usize = 1;

/// The value shape of a map, or null.
pub(crate) unsafe fn map_shape(map: *const LinMap) -> *const Shape {
    let shape = (*map).shape.load(Ordering::Relaxed);
    if shape.addr() & DECLARED_RECORD != 0 {
        return std::ptr::null();
    }
    shape
}

/// The identity of the record type a record held as a map was first boxed as, or 0.
pub(crate) unsafe fn declared_record(map: *const LinMap) -> u64 {
    let shape = (*map).shape.load(Ordering::Relaxed);
    if shape.addr() & DECLARED_RECORD == 0 {
        return 0;
    }
    (*shape.map_addr(|a| a & !DECLARED_RECORD)).id
}

unsafe fn set_map_shape(map: *mut LinMap, shape: *const Shape) {
    if map_shape(map).is_null()
        && !crate::string::rc_is_frozen(crate::string::rc_peek(&(*map).refcount))
        && (*map).read_only & crate::map::MAP_READ_ONLY == 0
    {
        (*map).shape.store(shape as *mut Shape, Ordering::Relaxed);
    }
}

/// Give a container made from `src` (a copy, a slice) the shape `src` has.
pub(crate) unsafe fn copy_list_shape(dst: *mut LinArray, src: *const LinArray) {
    let shape = list_shape(src);
    if !shape.is_null() && (*dst).elem_tag == 0xFF {
        list_slot(dst).store(shape as *mut Shape, Ordering::Relaxed);
    }
}

pub(crate) unsafe fn copy_map_shape(dst: *mut LinMap, src: *const LinMap) {
    let shape = map_shape(src);
    if !shape.is_null() {
        (*dst).shape.store(shape as *mut Shape, Ordering::Relaxed);
    }
}

/// Check a value about to be stored in `arr`, faulting when it does not fit; the converted value
/// when the list needs another representation. The value is borrowed. A packed buffer of numbers is
/// checked by its own element tag. `at` is the position written, which gives a tuple's type.
pub(crate) unsafe fn conform_element(arr: *const LinArray, at: Option<i64>, value: *const TaggedVal) -> Option<Owned> {
    if (*arr).elem_tag == 0xFF && !value.is_null() && taken_as_is(list_shape(arr), &*value) {
        return None;
    }
    one_store(|| conform_element_part(arr, at, value))
}

/// Whether storing `value` in a list whose elements are of `shape` is sure to neither convert it nor fault,
/// which its tag and a record's descriptor tell without walking it. `false` leaves it to the full check.
#[inline]
unsafe fn taken_as_is(shape: *const Shape, value: &TaggedVal) -> bool {
    let Some(shape) = shape.as_ref() else { return false };
    if shape.accepts & bits::RECURSIVE != 0 || is_tuple(shape) {
        return false;
    }
    let kind = match value.tag {
        TAG_NULL => bits::NULL,
        TAG_BOOL => bits::BOOL,
        TAG_STR => bits::STRING,
        // (no shape converts or looks into a sum value)
        TAG_SUMNODE => return shape.accepts & bits::OBJECT != 0,
        TAG_RECORD => return value.payload != 0 && takes_layout(shape, *((value.payload as *const u8).add(16) as *const *const u8)),
        tag => return tag as u32 == shape.number && shape.accepts & bits::LITERAL == 0,
    };
    shape.accepts & kind != 0 && shape.accepts & bits::LITERAL == 0
}

/// Whether every record described by `desc` is of the type of `shape`.
unsafe fn takes_layout(shape: &Shape, desc: *const u8) -> bool {
    if desc.is_null() {
        return false;
    }
    if shape.schema.is_null() {
        // A shape that states no record, map or field takes any record as it is.
        let states_none = shape.record.is_null() && shape.map.is_null() && shape.slots.is_null();
        return desc == shape.record || (states_none && shape.accepts & bits::OBJECT != 0);
    }
    let mut at = shape.members;
    while !at.is_null() && !(*at).is_null() {
        if *at == desc {
            return true;
        }
        at = at.add(1);
    }
    false
}

unsafe fn conform_element_part(arr: *const LinArray, at: Option<i64>, value: *const TaggedVal) -> Option<Owned> {
    let tag = (*arr).elem_tag;
    let null = TaggedVal { tag: TAG_NULL, _pad: [0; 7], payload: 0 };
    let value = if value.is_null() { &null } else { &*value };
    let conformed = if tag == 0xFF {
        let mut shape = list_shape(arr);
        if let Some(at) = at {
            if !shape.is_null() && is_tuple(&*shape) {
                if let Some(slot) = slots_of(&*shape).get(at as usize) {
                    shape = slot.shape;
                    let conformed = conform(shape, value).unwrap_or_else(|e| e.fault("tuple"));
                    if takes_stamp(shape) {
                        stamp_value(shape, conformed.as_ref().map_or(value, |c| &c.0));
                    }
                    return conformed;
                }
            }
        }
        let conformed = conform(shape, value);
        if let Ok(converted) = &conformed {
            stamp_stored_tuple(shape, converted.as_ref().map_or(value, |c| &c.0));
        }
        conformed
    } else if is_record_array(arr) {
        match value.tag {
            TAG_MAP | TAG_RECORD => conform_record((*arr).elem_named_desc, value),
            // A push of a non-record faults in the append itself.
            _ if at.is_none() => Ok(None),
            TAG_SUMNODE => Ok(None),
            _ => Err(Misfit::Value(None)),
        }
    } else {
        Ok(None)
    };
    conformed.unwrap_or_else(|e| e.fault("list"))
}

/// [`conform_element`] for a value about to be stored in `map`.
pub(crate) unsafe fn conform_entry(map: *const LinMap, value: *const TaggedVal) -> Option<Owned> {
    one_store(|| conform_entry_part(map, value))
}

unsafe fn conform_entry_part(map: *const LinMap, value: *const TaggedVal) -> Option<Owned> {
    let shape = map_shape(map);
    if shape.is_null() {
        return None;
    }
    let null = TaggedVal { tag: TAG_NULL, _pad: [0; 7], payload: 0 };
    let value = if value.is_null() { &null } else { &*value };
    let converted = conform(shape, value).unwrap_or_else(|e| e.fault("map"));
    stamp_stored_tuple(shape, converted.as_ref().map_or(value, |c| &c.0));
    converted
}

/// Give a tuple stored into a slot of `shape` the types of its positions.
unsafe fn stamp_stored_tuple(shape: *const Shape, value: &TaggedVal) {
    if !shape.is_null() && !(*shape).list.is_null() && is_tuple(&*(*shape).list) {
        stamp_value(shape, value);
    }
}

/// The element of `arr` at `i` as an owned value.
unsafe fn element(arr: *const LinArray, i: i64) -> Owned {
    let boxed = crate::array::lin_array_get_tagged(arr, i);
    if boxed.is_null() {
        return Owned::new(TAG_NULL, 0);
    }
    let value = *boxed;
    // The box's reference moves into the returned value.
    lin_tagged_free_box(boxed as *mut u8);
    Owned(value)
}

unsafe fn conform_list(shape: *const Shape, arr: *mut LinArray) -> Conformed {
    if arr.is_null() || shape.is_null() {
        return Ok(None);
    }
    let element_shape = &*shape;
    let tag = (*arr).elem_tag;
    let len = (*arr).len as i64;
    if tag == 0xFF && list_shape(arr) == shape {
        return Ok(None);
    }
    // A list of one-byte flags is shared, as a tagged list of them is, wherever each may be read.
    if tag == TAG_BOOL && !is_tuple(element_shape) && (len == 0 || element_shape.accepts & bits::BOOL != 0) {
        set_list_shape(arr, shape);
        return Ok(None);
    }
    if is_tuple(element_shape) {
        return conform_tuple(shape, arr);
    }
    if let Some(packed) = packed_tag(element_shape) {
        if tag == packed {
            return Ok(None);
        }
        if is_record_array(arr) {
            return Err(Misfit::Value(None));
        }
        // Check every element before anything changes.
        let mut converted = Vec::with_capacity(len as usize);
        for i in 0..len {
            let value = element(arr, i);
            let new = conform(shape, &value.0)?;
            converted.push(new.unwrap_or(value).take());
        }
        if tag == 0xFF && may_repack(arr) {
            crate::narrow::repack(arr, packed);
            return Ok(None);
        }
        let copy = crate::array::lin_array_alloc(len.max(4) as u64);
        for value in &converted {
            crate::array::lin_array_push_tagged(copy, value as *const TaggedVal as *const u8);
        }
        crate::narrow::repack(copy, packed);
        return Ok(Some(Owned::new(TAG_ARRAY, copy as u64)));
    }
    if is_record_list(element_shape) {
        if is_record_array(arr) && records_fit(arr, element_shape.record)? {
            return Ok(None);
        }
        let desc = element_shape.record;
        // Converting the list itself keeps every holder on it, when nothing else holds what changes.
        let in_place = tag == 0xFF && may_repack(arr) && (0..len).all(|i| becomes_record_unseen(arr, i, desc));
        let out = crate::array::lin_sealed_ptr_array_alloc_with(
            len.max(4) as u64,
            desc,
            crate::sealed::build_heap_desc_from_named_desc(desc),
        );
        let owned = Owned::new(TAG_ARRAY, out as u64);
        for i in 0..len {
            let value = element(arr, i);
            let record = conform(shape, &value.0)?.unwrap_or(value);
            if record.0.tag != TAG_RECORD {
                return Err(Misfit::Value(None));
            }
            crate::array::lin_sealed_ptr_array_push(out, record.0.payload as *mut u8);
        }
        if in_place {
            // The header keeps its address and count; the old slots leave with the temporary one.
            std::ptr::swap_nonoverlapping(arr, out, 1);
            std::mem::swap(&mut (*arr).refcount, &mut (*out).refcount);
            return Ok(None);
        }
        return Ok(Some(owned));
    }
    let packed_records = is_record_array(arr);
    if packed_records {
        let held = (*arr).elem_named_desc;
        if !held.is_null() && (held == element_shape.record || held == element_shape.own) {
            return Ok(None);
        }
        // A list of records of another layout is shared as it is when every value in it can be read.
        if !element_shape.record.is_null() && records_read_as(arr, element_shape.record)? {
            return Ok(None);
        }
    }
    // First, so that an element made a record here is not a change that copies the list.
    settle_records(element_shape, arr);
    let mut changes = Vec::new();
    for i in 0..len {
        let value = element(arr, i);
        if let Some(new) = conform(shape, &value.0)? {
            changes.push((i, new));
        }
    }
    if packed_records && changes.is_empty() {
        return Ok(None);
    }
    // A packed buffer where a tagged list is expected could not take the other values the type
    // allows, so it is copied too.
    if tag == 0xFF && changes.is_empty() {
        set_list_shape(arr, shape);
        stamp_elements(element_shape, shape, arr);
        return Ok(None);
    }
    let copy = crate::array::lin_array_alloc(len.max(4) as u64);
    let owned = Owned::new(TAG_ARRAY, copy as u64);
    let mut changes = changes.into_iter().peekable();
    for i in 0..len {
        let value = match changes.next_if(|(at, _)| *at == i) {
            Some((_, new)) => new,
            None => element(arr, i),
        };
        let value = value.take();
        crate::array::lin_array_push_tagged(copy, &value as *const TaggedVal as *const u8);
    }
    set_list_shape(copy, shape);
    stamp_elements(element_shape, shape, copy);
    Ok(Some(owned))
}

/// In a list of a recursive or an optional record, make each map that only the list holds, with exactly the record's
/// fields, that record. Typed code reads a record out of a map by copying it, so a write through the
/// list would otherwise reach only the copy.
unsafe fn settle_records(element: &Shape, arr: *mut LinArray) {
    // A record type written out inside its own body has no recursive shape, only the record's.
    let desc = if element.accepts & bits::RECURSIVE != 0 {
        element.own
    } else if element.accepts == bits::NULL | bits::OBJECT && element.map.is_null() && element.schema.is_null() {
        element.record
    } else {
        std::ptr::null()
    };
    if desc.is_null() || (*arr).elem_tag != 0xFF || !may_repack(arr) {
        return;
    }
    // A list reached again while its own elements are being made is left to the walk already on it.
    let _met = crate::deep::met_scope();
    let list = TaggedVal { tag: TAG_ARRAY, _pad: [0; 7], payload: arr as u64 };
    if crate::deep::meet(&list, desc as usize, SETTLING).is_none() {
        return;
    }
    for i in 0..(*arr).len as i64 {
        let slot = (*arr).data.add(i as usize) as *mut TaggedVal;
        if (*slot).tag != TAG_MAP || !becomes_record_unseen(arr, i, desc) {
            continue;
        }
        // A map that cannot be made the record stays as it is.
        if let Ok(Some(record)) = conform_record(desc, &*slot) {
            let map = std::ptr::replace(slot, record.take());
            release_tagged_payload_pub(&map);
        }
    }
}

/// The [`crate::deep::meet`] mode of [`settle_records`], apart from those of the checks.
const SETTLING: u8 = 16;

fn is_tuple(shape: &Shape) -> bool {
    shape.accepts & bits::TUPLE != 0 && !shape.slots.is_null()
}

/// [`conform_list`] for a tuple: the list takes each position's type.
unsafe fn conform_tuple(shape: *const Shape, arr: *mut LinArray) -> Conformed {
    let slots = slots_of(&*shape);
    let len = (*arr).len as i64;
    if len != slots.len() as i64 {
        return Err(Misfit::Value(Some(format!("the tuple has {} positions", slots.len()))));
    }
    let mut changes = Vec::new();
    for (i, slot) in slots.iter().enumerate() {
        let value = element(arr, i as i64);
        if let Some(new) = conform(slot.shape, &value.0)? {
            changes.push((i as i64, new));
        }
    }
    // A tuple that fits may be a conversion's source, whose owner declares it wider: only a store
    // stamps it.
    if changes.is_empty() {
        return Ok(None);
    }
    let copy = crate::array::lin_array_alloc(len.max(4) as u64);
    let owned = Owned::new(TAG_ARRAY, copy as u64);
    let mut changes = changes.into_iter().peekable();
    for i in 0..len {
        let value = match changes.next_if(|(at, _)| *at == i) {
            Some((_, new)) => new,
            None => element(arr, i),
        };
        let value = value.take();
        crate::array::lin_array_push_tagged(copy, &value as *const TaggedVal as *const u8);
    }
    set_list_shape(copy, shape);
    stamp_positions(&*shape, copy);
    Ok(Some(owned))
}

unsafe fn stamp_positions(shape: &Shape, arr: *mut LinArray) {
    if (*arr).elem_tag != 0xFF {
        return;
    }
    for (i, slot) in slots_of(shape).iter().enumerate().take((*arr).len as usize) {
        if takes_stamp(slot.shape) {
            stamp_value(slot.shape, &*((*arr).data.add(i) as *const TaggedVal));
        }
    }
}

unsafe fn conform_map(shape: *const Shape, map: *mut LinMap) -> Conformed {
    if map.is_null() || map_shape(map) == shape {
        return Ok(None);
    }
    let mut changes: Vec<(u64, Owned)> = Vec::new();
    let mut misfit = None;
    crate::map::map_for_each_slot(map, |key, value| {
        if misfit.is_none() {
            match conform(shape, &value) {
                Ok(Some(new)) => changes.push((key, new)),
                Ok(None) => {}
                Err(e) => misfit = Some(e),
            }
        }
    });
    if let Some(e) = misfit {
        return Err(e);
    }
    if changes.is_empty() {
        set_map_shape(map, shape);
        stamp_values(&*shape, shape, map);
        return Ok(None);
    }
    let copy = crate::map::lin_map_alloc_like(map);
    crate::map::lin_map_merge(copy, map);
    for (key, new) in &changes {
        crate::map::lin_map_set_raw_key(copy, *key, &new.0);
    }
    set_map_shape(copy, shape);
    stamp_values(&*shape, shape, copy);
    Ok(Some(Owned::new(TAG_MAP, copy as u64)))
}

/// Whether element `i` of the tagged list `arr` is a `desc` record, or an object only the list holds
/// with exactly its fields.
unsafe fn becomes_record_unseen(arr: *const LinArray, i: i64, desc: *const u8) -> bool {
    let slot = &*((*arr).data.add(i as usize) as *const TaggedVal);
    match slot.tag {
        TAG_RECORD => crate::sealed::named_desc_same(*((slot.payload as *const u8).add(16) as *const *const u8), desc),
        TAG_MAP => {
            let map = slot.payload as *const LinMap;
            let mut fields = 0;
            let mut present = true;
            crate::sealed::record_walk_fields(desc, |name, _, _, _| {
                fields += 1;
                present &= crate::map::map_value(map, crate::sealed::field_name_key(name)).is_some();
            });
            present && crate::string::rc_peek(&(*map).refcount) == 1 && (*map).read_only & crate::map::MAP_READ_ONLY == 0 && (*map).len == fields
        }
        _ => false,
    }
}

/// Whether `value` is a tagged list of `desc` records, held in a field of a `desc` record.
unsafe fn lists_own_kind(desc: *const u8, field: *const Shape, value: &TaggedVal) -> bool {
    if value.tag != TAG_ARRAY || (*(value.payload as *const LinArray)).elem_tag != 0xFF {
        return false;
    }
    let element = (*field).list;
    !element.is_null() && !(*element).record.is_null() && crate::sealed::named_desc_same((*element).record, desc)
}

/// Whether the record `source` can be used as it is where a `desc` record is expected, so it stays
/// shared: the layout matches, and no list or map in it needs a converted copy.
unsafe fn record_fits(source: *const u8, desc: *const u8) -> Result<bool, Misfit> {
    use lin_common::tags::{NKIND_ARRAY, NKIND_MAP, NKIND_SEALED};
    let own = *(source.add(16) as *const *const u8);
    if own == desc {
        return Ok(true);
    }
    if !crate::sealed::named_desc_same(own, desc) {
        return Ok(false);
    }
    let mut verdict = Ok(true);
    crate::sealed::record_walk_fields(desc, |name, _, nkind, nested| {
        if !matches!(verdict, Ok(true)) || nested.is_null() || !matches!(nkind, NKIND_ARRAY | NKIND_MAP | NKIND_SEALED) {
            return;
        }
        let field = crate::sealed::lin_record_get_field(source, crate::sealed::field_name_key(name));
        if field.is_null() {
            return;
        }
        // A record that lists its own kind keeps that list tagged, so there is nothing to convert.
        if nkind == NKIND_ARRAY && lists_own_kind(desc, nested as *const Shape, &*(field as *const TaggedVal)) {
            lin_tagged_release(field);
            return;
        }
        match conform_row(desc, name, nkind, nested, &*(field as *const TaggedVal)) {
            Ok(None) => {}
            Ok(Some(_)) => verdict = Ok(false),
            Err(Misfit::Value(detail) | Misfit::Field(_, detail)) => {
                verdict = Err(Misfit::Field(String::from_utf8_lossy(name).into_owned(), detail))
            }
        }
        lin_tagged_release(field);
    });
    verdict
}

/// Whether every field a `desc` record reads is in the record `source` as a value of its type, so
/// that `source` can be shared whatever its layout and whatever else it holds.
unsafe fn reads_as(source: *const u8, desc: *const u8) -> Result<bool, Misfit> {
    use lin_common::tags::NKIND_SEALED;
    if *(source.add(16) as *const *const u8) == desc {
        return Ok(true);
    }
    let Some(_open) = crate::deep::open(source as usize, desc as usize) else {
        return Ok(true);
    };
    let mut verdict = Ok(true);
    crate::sealed::record_walk_fields(desc, |name, _, nkind, nested| {
        if !matches!(verdict, Ok(true)) {
            return;
        }
        let (declared, field) = crate::sealed::record_get_field_found(source, name);
        if !declared {
            verdict = Ok(false);
            return;
        }
        let null = TaggedVal { tag: TAG_NULL, _pad: [0; 7], payload: 0 };
        let value = if field.is_null() { &null } else { &*(field as *const TaggedVal) };
        let read = if nkind == NKIND_SEALED && value.tag == TAG_RECORD && !nested.is_null() {
            reads_as(value.payload as *const u8, nested)
        } else {
            conform_row(desc, name, nkind, nested, value).map(|converted| converted.is_none())
        };
        verdict = read.map_err(|e| match e {
            Misfit::Value(detail) | Misfit::Field(_, detail) => {
                Misfit::Field(String::from_utf8_lossy(name).into_owned(), detail)
            }
        });
        lin_tagged_release(field);
    });
    verdict
}

/// [`reads_as`] for every record of the record list `arr`.
unsafe fn records_read_as(arr: *const LinArray, desc: *const u8) -> Result<bool, Misfit> {
    for i in 0..(*arr).len as i64 {
        let value = element(arr, i);
        if value.0.tag != TAG_RECORD || !reads_as(value.0.payload as *const u8, desc)? {
            return Ok(false);
        }
    }
    Ok(true)
}

/// [`record_fits`] for every record of the record list `arr`.
unsafe fn records_fit(arr: *const LinArray, desc: *const u8) -> Result<bool, Misfit> {
    if (*arr).elem_named_desc == desc {
        return Ok(true);
    }
    if !crate::sealed::named_desc_same((*arr).elem_named_desc, desc) {
        return Ok(false);
    }
    for i in 0..(*arr).len as i64 {
        let value = element(arr, i);
        if value.0.tag == TAG_RECORD && !record_fits(value.0.payload as *const u8, desc)? {
            return Ok(false);
        }
    }
    Ok(true)
}

/// A record laid out as `desc` with the fields of `value` (a record or a map).
unsafe fn conform_record(desc: *const u8, value: &TaggedVal) -> Conformed {
    let source = value.payload as *const u8;
    if value.payload == 0 {
        return Ok(None);
    }
    let Some(_open) = crate::deep::open(value.payload as usize, desc as usize) else {
        // A record of this layout that holds itself is shared as it is; a copy of one cannot be made.
        let same = value.tag == TAG_RECORD && crate::sealed::named_desc_same(*(source.add(16) as *const *const u8), desc);
        return if same { Ok(None) } else { Err(Misfit::Value(Some("the value contains itself".to_string()))) };
    };
    if value.tag == TAG_RECORD && record_fits(source, desc)? {
        return Ok(None);
    }
    let map = crate::map::dynamic_to_map(value);
    let _map = Owned::new(TAG_MAP, map as u64);
    let fields = crate::map::lin_map_alloc_mixed(0, crate::map::KEY_KIND_STRING);
    let _fields = Owned::new(TAG_MAP, fields as u64);
    let mut misfit = None;
    crate::sealed::record_walk_fields(desc, |name, _, nkind, nested| {
        if misfit.is_some() {
            return;
        }
        let key = crate::sealed::field_name_key(name);
        let field = crate::map::map_value(map, key).unwrap_or(TaggedVal { tag: TAG_NULL, _pad: [0; 7], payload: 0 });
        match conform_row(desc, name, nkind, nested, &field) {
            Ok(new) => crate::map::lin_map_set(fields, key, new.as_ref().map_or(&field, |n| &n.0)),
            Err(e) => {
                let detail = match e {
                    Misfit::Value(detail) | Misfit::Field(_, detail) => detail,
                };
                misfit = Some(Misfit::Field(String::from_utf8_lossy(name).into_owned(), detail));
            }
        }
    });
    if let Some(e) = misfit {
        return Err(e);
    }
    let record = crate::sealed::alloc_sealed_struct_from_map(fields, desc, crate::sealed::build_heap_desc_from_named_desc(desc));
    Ok(Some(Owned::new(TAG_RECORD, record as u64)))
}

/// Check `value` against the record field of kind `nkind` (`nested` is its descriptor row's).
/// [`conform_field`] for the row of the field `name` of a record laid out as `desc`.
pub(crate) unsafe fn conform_row(desc: *const u8, name: &[u8], nkind: u32, nested: *const u8, value: &TaggedVal) -> Conformed {
    use lin_common::tags::{TAG_MAP, TAG_OBJECT, TAG_RECORD, TAG_SUMNODE};
    if !matches!(value.tag, TAG_OBJECT | TAG_MAP | TAG_RECORD | TAG_SUMNODE)
        && nkind == lin_common::tags::NKIND_SEALED
        && crate::sealed::row_refuses_null(desc, name)
    {
        let record = Shape {
            accepts: bits::OBJECT,
            number: 0,
            list: std::ptr::null(),
            map: std::ptr::null(),
            record: std::ptr::null(),
            id: 0,
            slots: std::ptr::null(),
            schema: std::ptr::null(),
            own: std::ptr::null(),
            members: std::ptr::null(),
        };
        return Err(describe(Misfit::Value(None), &record, value));
    }
    conform_field(nkind, nested, value)
}

pub(crate) unsafe fn conform_field(nkind: u32, nested: *const u8, value: &TaggedVal) -> Conformed {
    use lin_common::tags::*;
    let plain = |accepts: u32, number: u8| Shape {
        accepts,
        number: number as u32,
        list: std::ptr::null(),
        map: std::ptr::null(),
        record: std::ptr::null(),
        id: 0,
        slots: std::ptr::null(),
        schema: std::ptr::null(),
        own: std::ptr::null(),
        members: std::ptr::null(),
    };
    // A row of a scalar or string kind carries a shape when its type is a literal one.
    if !nested.is_null() && !matches!(nkind, NKIND_ARRAY | NKIND_MAP | NKIND_SEALED | NKIND_TAGGED | NKIND_SUMNODE) {
        return conform(nested as *const Shape, value);
    }
    let field = match nkind {
        NKIND_INT8 => plain(bits::NUMBER, TAG_INT8),
        NKIND_INT16 => plain(bits::NUMBER, TAG_INT16),
        NKIND_INT32 => plain(bits::NUMBER, TAG_INT32),
        NKIND_INT64 => plain(bits::NUMBER, TAG_INT64),
        NKIND_UINT8 => plain(bits::NUMBER, TAG_UINT8),
        NKIND_UINT16 => plain(bits::NUMBER, TAG_UINT16),
        NKIND_UINT32 => plain(bits::NUMBER, TAG_UINT32),
        NKIND_UINT64 => plain(bits::NUMBER, TAG_UINT64),
        // A packed slot takes a number of either float width.
        NKIND_FLOAT32 | NKIND_FLOAT64 => plain(bits::NUMBER, 0),
        NKIND_BOOL => plain(bits::BOOL, 0),
        NKIND_STRING => plain(bits::STRING, 0),
        // A nullable record field (`R | Null`) is a raw nullable pointer: `null` clears it.
        NKIND_SEALED => Shape { record: nested, ..plain(bits::OBJECT | bits::NULL, 0) },
        NKIND_ARRAY | NKIND_MAP | NKIND_TAGGED => {
            if !nested.is_null() {
                return conform(nested as *const Shape, value).map_err(|e| describe(e, &*(nested as *const Shape), value));
            }
            match nkind {
                NKIND_ARRAY => plain(bits::LIST, 0),
                NKIND_MAP => plain(bits::OBJECT, 0),
                _ => return Ok(None),
            }
        }
        // A sum is projected by the pack, which faults on a value that is not of it.
        _ => return Ok(None),
    };
    conform(&field, value).map_err(|e| describe(e, &field, value))
}

unsafe fn stamp_elements(element_shape: &Shape, shape: *const Shape, arr: *mut LinArray) {
    if holds_shaped(element_shape) && (*arr).elem_tag == 0xFF {
        for i in 0..(*arr).len as usize {
            let slot = &*(*arr).data.add(i);
            let value = &*(slot as *const _ as *const TaggedVal);
            // Only a list or map takes a shape: most elements are records and scalars.
            if matches!(value.tag, TAG_ARRAY | TAG_MAP) {
                stamp_value(shape, value);
            }
        }
    }
}

unsafe fn stamp_values(value_shape: &Shape, shape: *const Shape, map: *mut LinMap) {
    if holds_shaped(value_shape) {
        crate::map::map_for_each_slot(map, |_, value| stamp_value(shape, &value));
    }
}

/// Give the containers inside `value`, a value of type `shape`, the shapes of their elements.
pub(crate) unsafe fn stamp_value(shape: *const Shape, value: &TaggedVal) {
    if shape.is_null() || value.payload == 0 {
        return;
    }
    let shape = &*shape;
    match value.tag {
        TAG_ARRAY if !shape.list.is_null() => {
            let arr = value.payload as *mut LinArray;
            let element_shape = &*shape.list;
            // A list already stamped has stamped elements. A list of packed numbers is stamped so
            // that what replaces its elements is checked.
            // A list of one-byte flags keeps its shape for when it becomes a tagged list.
            if matches!((*arr).elem_tag, 0xFF | crate::tagged::TAG_BOOL) && list_shape(arr).is_null() && !is_record_list(element_shape) {
                set_list_shape(arr, shape.list);
                if is_tuple(element_shape) {
                    stamp_positions(element_shape, arr);
                } else {
                    stamp_elements(element_shape, shape.list, arr);
                }
            }
        }
        TAG_MAP if is_map_record(shape) => declare_record(value.payload as *mut LinMap, shape),
        TAG_MAP if !shape.map.is_null() => {
            let map = value.payload as *mut LinMap;
            if map_shape(map).is_null() {
                set_map_shape(map, shape.map);
                stamp_values(&*shape.map, shape.map, map);
            }
        }
        _ => {}
    }
}

/// Give the list or map in the field `key` of a record described by `desc` the shape the field is
/// declared with: a test is about to walk it, and may not change what its owner declared wider.
#[inline(always)]
pub(crate) unsafe fn stamp_field(desc: *const u8, key: &[u8], value: *const TaggedVal) {
    if !value.is_null() && matches!((*value).tag, TAG_ARRAY | TAG_MAP) {
        stamp_declared_field(desc, key, value);
    }
}

#[inline(never)]
unsafe fn stamp_declared_field(desc: *const u8, key: &[u8], value: *const TaggedVal) {
    use lin_common::tags::{NKIND_ARRAY, NKIND_MAP, NKIND_TAGGED};
    if desc.is_null() {
        return;
    }
    if let Some((_, NKIND_ARRAY | NKIND_MAP | NKIND_TAGGED, nested)) = crate::sealed::record_find_field(desc, key) {
        stamp_value(nested as *const Shape, &*value);
    }
}

/// Whether an `is` walk of the field `key` of `value` would leave it as it is, so that a test
/// answered without the walk is the same test. A walk gives a list or map that has no shape yet the
/// one its owner declares, marks a list it matched as not of numbers, and may convert either.
///
/// This is read off the value as it is now: nothing is written or remembered.
#[no_mangle]
pub unsafe extern "C" fn lin_value_field_settled(value: *const TaggedVal, key: *const LinString) -> bool {
    if value.is_null() || (*value).payload == 0 {
        return true;
    }
    let found = match (*value).tag {
        TAG_MAP => crate::map::map_value((*value).payload as *const LinMap, key),
        TAG_RECORD => {
            let record = (*value).payload as *const u8;
            let desc = *(record.add(16) as *const *const u8);
            match crate::sealed::record_find_field(desc, (*key).as_str().as_bytes()) {
                None => None,
                Some((_, nkind, _)) if is_plain_kind(nkind) => None,
                Some((offset, nkind, _)) => Some(held(record.add(offset as usize), nkind)),
            }
        }
        _ => None,
    };
    found.map_or(true, |found| settled(&found, 0, &mut { SETTLED_BUDGET }))
}

/// The containers one [`settled`] looks into before it leaves the value to the walk, which visits
/// each once however they are shared.
const SETTLED_BUDGET: u32 = 64;

/// Whether no walk can write anywhere in `value`: every list and map in it already has the shape and
/// marks a walk would give it, and every value in those is of a kind a walk leaves alone.
unsafe fn settled(value: &TaggedVal, depth: u32, budget: &mut u32) -> bool {
    if value.payload == 0 || !matches!(value.tag, TAG_ARRAY | TAG_MAP | TAG_RECORD | TAG_SUMNODE) {
        return true;
    }
    if depth >= 8 || *budget == 0 {
        return false;
    }
    *budget -= 1;
    match value.tag {
        TAG_ARRAY => {
            let arr = value.payload as *const LinArray;
            match (*arr).elem_tag {
                // Stamped, so that every store is checked, and marked as walked.
                0xFF => holds_only(list_shape(arr), bits::NULL | bits::BOOL | bits::STRING) && crate::narrow::is_kept(arr),
                SEALED_ARRAY_TAG => records_settled(arr, depth, budget, |i| {
                    ((*arr).data as *const u8).add(i * (*arr).elem_stride as usize)
                }),
                SEALED_PTR_ARRAY_TAG => records_settled(arr, depth, budget, |i| {
                    let record = *((*arr).data as *const *const u8).add(i);
                    if record.is_null() { record } else { record.add(crate::sealed::SEALED_HEADER) }
                }),
                _ => true,
            }
        }
        TAG_MAP => {
            let map = value.payload as *const LinMap;
            holds_only(map_shape(map), bits::NULL | bits::BOOL | bits::STRING | bits::NUMBER)
        }
        TAG_RECORD => {
            let record = value.payload as *const u8;
            let desc = *(record.add(16) as *const *const u8);
            fields_settled(record.add(crate::sealed::SEALED_HEADER), desc, depth, budget)
        }
        _ => false,
    }
}

/// Whether `shape` is recorded and accepts nothing outside `kinds`.
unsafe fn holds_only(shape: *const Shape, kinds: u32) -> bool {
    !shape.is_null() && (*shape).accepts != 0 && (*shape).accepts & !(kinds | bits::LITERAL) == 0
}

/// [`settled`] for a list of records, `payload` giving the fields of each.
unsafe fn records_settled(
    arr: *const LinArray,
    depth: u32,
    budget: &mut u32,
    payload: impl Fn(usize) -> *const u8,
) -> bool {
    let desc = (*arr).elem_named_desc;
    if holds_no_container(desc) {
        return true;
    }
    (0..(*arr).len as usize).all(|i| {
        let fields = payload(i);
        if fields.is_null() {
            return true;
        }
        if *budget == 0 {
            return false;
        }
        *budget -= 1;
        fields_settled(fields, desc, depth + 1, budget)
    })
}

/// [`settled`] for the fields of one record, which start at `fields`, past any header.
unsafe fn fields_settled(fields: *const u8, desc: *const u8, depth: u32, budget: &mut u32) -> bool {
    let mut all = !desc.is_null();
    crate::sealed::record_walk_fields(desc, |_, offset, nkind, _| {
        if all && !is_plain_kind(nkind) {
            let slot = fields.add(offset as usize - crate::sealed::SEALED_HEADER);
            all = settled(&held(slot, nkind), depth + 1, budget);
        }
    });
    all
}

/// The value in the record slot at `slot` of a kind that is not plain, borrowed.
unsafe fn held(slot: *const u8, nkind: u32) -> TaggedVal {
    use lin_common::tags::*;
    let tag = match nkind & !NKIND_NOT_NULL {
        NKIND_ARRAY => TAG_ARRAY,
        NKIND_MAP => TAG_MAP,
        NKIND_SEALED => TAG_RECORD,
        NKIND_SUMNODE => TAG_SUMNODE,
        _ => return std::ptr::read(slot as *const TaggedVal),
    };
    TaggedVal { tag, _pad: [0; 7], payload: *(slot as *const u64) }
}

/// Whether a record field of this kind can hold nothing a walk changes.
fn is_plain_kind(nkind: u32) -> bool {
    use lin_common::tags::*;
    !matches!(nkind & !NKIND_NOT_NULL, NKIND_ARRAY | NKIND_SEALED | NKIND_MAP | NKIND_SUMNODE | NKIND_TAGGED)
}

unsafe fn holds_no_container(desc: *const u8) -> bool {
    let mut none = !desc.is_null();
    crate::sealed::record_walk_fields(desc, |_, _, nkind, _| none &= is_plain_kind(nkind));
    none
}

/// Called where a value of a typed container becomes an `AnyVal`: `value` is the boxed value and
/// `shape` its static type.
#[no_mangle]
pub unsafe extern "C" fn lin_shape_stamp(value: *const TaggedVal, shape: *const Shape) {
    if !value.is_null() {
        stamp_value(shape, &*value);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const STRING: Shape = Shape {
        accepts: bits::STRING,
        number: 0,
        list: std::ptr::null(),
        map: std::ptr::null(),
        record: std::ptr::null(),
        id: 0,
        slots: std::ptr::null(),
        schema: std::ptr::null(),
        own: std::ptr::null(),
        members: std::ptr::null(),
    };
    const STRINGS: Shape = Shape { accepts: bits::LIST, list: &STRING, ..STRING };
    const STRING_MAP: Shape = Shape { accepts: bits::OBJECT, map: &STRING, ..STRING };

    // Shapes are constants; the raw pointers only ever read them.
    unsafe impl Sync for Shared {}
    unsafe impl Send for Shared {}
    #[derive(Clone, Copy)]
    struct Shared(*mut LinArray, *mut LinMap);

    #[test]
    fn threads_may_stamp_the_same_containers() {
        unsafe {
            let list = crate::array::lin_array_alloc(4);
            let map = crate::map::lin_map_alloc(0, crate::map::KEY_KIND_STRING);
            let shared = Shared(list, map);
            std::thread::scope(|scope| {
                for _ in 0..4 {
                    scope.spawn(move || {
                        let shared = shared;
                        let list_value = TaggedVal { tag: TAG_ARRAY, _pad: [0; 7], payload: shared.0 as u64 };
                        let map_value = TaggedVal { tag: TAG_MAP, _pad: [0; 7], payload: shared.1 as u64 };
                        for _ in 0..100 {
                            lin_shape_stamp(&list_value, &STRINGS);
                            lin_shape_stamp(&map_value, &STRING_MAP);
                            assert_eq!(list_shape(shared.0), &STRING as *const Shape);
                            assert_eq!(map_shape(shared.1), &STRING as *const Shape);
                        }
                    });
                }
            });
            crate::array::lin_array_release(list);
            crate::map::lin_map_release(map);
        }
    }

    #[test]
    fn a_frozen_container_is_not_stamped() {
        unsafe {
            let list = crate::array::lin_array_alloc(4);
            crate::frozen::freeze_array(list);
            let value = TaggedVal { tag: TAG_ARRAY, _pad: [0; 7], payload: list as u64 };
            lin_shape_stamp(&value, &STRINGS);
            assert!(list_shape(list).is_null());
        }
    }
}
