//! `serde` serialisation straight from Lin values, for `writeJson`: no intermediate
//! `serde_json::Value` tree. Object keys are written in byte order.

use std::borrow::Cow;
use std::cell::RefCell;
use std::collections::HashMap;
use std::rc::Rc;

use serde::ser::{Serialize, SerializeMap, SerializeSeq, Serializer};

use crate::array::{LinArray, SEALED_ARRAY_TAG, SEALED_PTR_ARRAY_TAG};
use crate::map::LinMap;
use crate::sealed::{NKind, SEALED_HEADER};
use crate::string::LinString;
use crate::tagged::*;

#[derive(Clone, Copy)]
struct Field {
    name: &'static str,
    offset: u32,
    nkind: u32,
}

/// The fields of each record shape met in one serialisation, sorted by name.
#[derive(Default)]
struct Shapes {
    last: RefCell<Option<(usize, Rc<[Field]>)>>,
    all: RefCell<HashMap<usize, Rc<[Field]>>>,
}

impl Shapes {
    unsafe fn fields(&self, named_desc: *const u8) -> Rc<[Field]> {
        if let Some((desc, fields)) = &*self.last.borrow() {
            if *desc == named_desc as usize {
                return fields.clone();
            }
        }
        let fields = self
            .all
            .borrow_mut()
            .entry(named_desc as usize)
            .or_insert_with(|| {
                let mut fields = Vec::new();
                crate::sealed::record_walk_fields(named_desc, |name, offset, nkind, _| {
                    let name: &'static str = std::mem::transmute(std::str::from_utf8_unchecked(name));
                    fields.push(Field { name, offset, nkind });
                });
                fields.sort_unstable_by_key(|f| f.name);
                fields.into()
            })
            .clone();
        *self.last.borrow_mut() = Some((named_desc as usize, fields.clone()));
        fields
    }
}

/// The entries of `map` as `toJson` names them, in insertion order. Each value is a borrowed copy: a
/// lookup's pointer may be to storage that later lookups reuse.
pub(crate) unsafe fn map_entries<'a>(map: *const LinMap) -> Vec<(Cow<'a, str>, TaggedVal)> {
    if map.is_null() || (*map).order.is_null() {
        return Vec::new();
    }
    let is_int = (*map).key_kind == crate::map::KEY_KIND_INT || (*map).key_kind == crate::map::KEY_KIND_DENSE;
    (0..(*map).len as usize)
        .map(|i| {
            let raw = *(*map).order.add(i);
            if is_int {
                let key = if (*map).key_unsigned != 0 { raw.to_string() } else { (raw as i64).to_string() };
                (Cow::Owned(key), crate::map::map_value_int(map, raw as i64).unwrap_unchecked())
            } else {
                let key = raw as *const LinString;
                let name = if key.is_null() { "" } else { (*key).as_str() };
                (Cow::Borrowed(name), crate::map::map_value(map, key).unwrap_unchecked())
            }
        })
        .collect()
}

#[derive(Clone, Copy)]
enum Node {
    Value(*const TaggedVal),
    Array(*const LinArray),
    Map(*const LinMap),
    /// A record, addressed as if it had a header, and its named descriptor.
    Record(*const u8, *const u8),
    SumNode(*mut u8),
    Slot(*const u8, Field),
}

struct Json<'s> {
    node: Node,
    shapes: &'s Shapes,
}

impl Json<'_> {
    fn child(&self, node: Node) -> Json<'_> {
        Json { node, shapes: self.shapes }
    }
}

unsafe fn record_node(record: *const u8) -> Node {
    Node::Record(record, *((record.add(16)) as *const *const u8))
}

impl Serialize for Json<'_> {
    fn serialize<S: Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
        unsafe {
            match self.node {
                Node::Value(tv) => {
                    if tv.is_null() {
                        return s.serialize_unit();
                    }
                    let payload = (*tv).payload;
                    match (*tv).tag {
                        TAG_BOOL => s.serialize_bool(payload != 0),
                        TAG_INT32 => s.serialize_i64(i64::from(payload as i32)),
                        TAG_INT64 => s.serialize_i64(payload as i64),
                        TAG_UINT64 => s.serialize_u64(payload),
                        TAG_FLOAT64 => s.serialize_f64(f64::from_bits(payload)),
                        TAG_FLOAT32 => s.serialize_f64(crate::string::f32_display_f64(f32::from_bits(payload as u32))),
                        TAG_STR => s.serialize_str((*(payload as *const LinString)).as_str()),
                        TAG_ARRAY => self.child(Node::Array(payload as *const LinArray)).serialize(s),
                        TAG_MAP => self.child(Node::Map(payload as *const LinMap)).serialize(s),
                        TAG_RECORD if payload != 0 => self.child(record_node(payload as *const u8)).serialize(s),
                        TAG_SUMNODE => self.child(Node::SumNode(payload as *mut u8)).serialize(s),
                        _ => s.serialize_unit(),
                    }
                }
                Node::Array(arr) => {
                    let len = (*arr).len as usize;
                    let mut seq = s.serialize_seq(Some(len))?;
                    for i in 0..len {
                        match (*arr).elem_tag {
                            0xFF => {
                                let elem = (*arr).data.add(i) as *const TaggedVal;
                                seq.serialize_element(&self.child(Node::Value(elem)))?;
                            }
                            SEALED_ARRAY_TAG => {
                                let payload = ((*arr).data as *const u8).add(i * (*arr).elem_stride as usize);
                                let record = Node::Record(payload.sub(SEALED_HEADER), (*arr).elem_named_desc);
                                seq.serialize_element(&self.child(record))?;
                            }
                            SEALED_PTR_ARRAY_TAG => {
                                let record = *(((*arr).data as *const *const u8).add(i));
                                let node = if record.is_null() { Node::Value(std::ptr::null()) } else { record_node(record) };
                                seq.serialize_element(&self.child(node))?;
                            }
                            _ => {
                                let elem = crate::array::lin_array_get_tagged(arr, i as i64);
                                let done = seq.serialize_element(&self.child(Node::Value(elem)));
                                if !elem.is_null() {
                                    lin_tagged_release(elem as *mut u8);
                                }
                                done?;
                            }
                        }
                    }
                    seq.end()
                }
                Node::Map(map) => {
                    let mut entries = map_entries(map);
                    entries.sort_unstable_by(|a, b| a.0.cmp(&b.0));
                    let mut object = s.serialize_map(Some(entries.len()))?;
                    for (key, value) in &entries {
                        object.serialize_entry(key.as_ref(), &self.child(Node::Value(value)))?;
                    }
                    object.end()
                }
                Node::Record(record, named_desc) => {
                    let fields = if named_desc.is_null() { Rc::from([]) } else { self.shapes.fields(named_desc) };
                    let mut object = s.serialize_map(Some(fields.len()))?;
                    for field in fields.iter() {
                        object.serialize_entry(field.name, &self.child(Node::Slot(record, *field)))?;
                    }
                    object.end()
                }
                Node::SumNode(node) => {
                    let map = crate::sumnode::lin_sumnode_materialize(node) as *mut LinMap;
                    if map.is_null() {
                        return s.serialize_unit();
                    }
                    let done = self.child(Node::Map(map)).serialize(s);
                    crate::map::lin_map_release(map);
                    done
                }
                Node::Slot(record, field) => {
                    let slot = record.add(field.offset as usize);
                    let pointer = || *(slot as *const *const u8);
                    let nested = |node: fn(*const u8) -> Node| {
                        let p = pointer();
                        if p.is_null() { Node::Value(std::ptr::null()) } else { node(p) }
                    };
                    match NKind::from_u32(field.nkind) {
                        Some(NKind::Int32) => s.serialize_i64(i64::from(*(slot as *const i32))),
                        Some(NKind::Int16) => s.serialize_i64(i64::from(*(slot as *const i16))),
                        Some(NKind::Int8) => s.serialize_i64(i64::from(*(slot as *const i8))),
                        Some(NKind::Int64) => s.serialize_i64(*(slot as *const i64)),
                        Some(NKind::UInt32) => s.serialize_u64(u64::from(*(slot as *const u32))),
                        Some(NKind::UInt16) => s.serialize_u64(u64::from(*(slot as *const u16))),
                        Some(NKind::UInt8) => s.serialize_u64(u64::from(*slot)),
                        Some(NKind::UInt64) => s.serialize_u64(*(slot as *const u64)),
                        Some(NKind::Float64) => s.serialize_f64(*(slot as *const f64)),
                        Some(NKind::Float32) => s.serialize_f64(crate::string::f32_display_f64(*(slot as *const f32))),
                        Some(NKind::Bool) => s.serialize_bool(*slot != 0),
                        Some(NKind::Str) => match (pointer() as *const LinString).as_ref() {
                            Some(string) => s.serialize_str(string.as_str()),
                            None => s.serialize_unit(),
                        },
                        Some(NKind::Array) => self.child(nested(|p| Node::Array(p.cast()))).serialize(s),
                        Some(NKind::Map) => self.child(nested(|p| Node::Map(p.cast()))).serialize(s),
                        Some(NKind::Sealed) => self.child(nested(|p| record_node(p))).serialize(s),
                        Some(NKind::SumNode) => self.child(nested(|p| Node::SumNode(p.cast_mut()))).serialize(s),
                        Some(NKind::Tagged) => self.child(Node::Value(slot.cast())).serialize(s),
                        None => s.serialize_unit(),
                    }
                }
            }
        }
    }
}

/// `value` as JSON text, indented when `pretty`.
pub(crate) unsafe fn to_bytes(value: *const u8, pretty: bool) -> Vec<u8> {
    let shapes = Shapes::default();
    let json = Json { node: Node::Value(value as *const TaggedVal), shapes: &shapes };
    let done = if pretty { serde_json::to_vec_pretty(&json) } else { serde_json::to_vec(&json) };
    done.unwrap_or_default()
}
