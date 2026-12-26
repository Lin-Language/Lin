//! `T.fromJson(readJson(path))` in one pass: records, lists and string-keyed maps are parsed
//! straight into `T`'s storage, and a sum type's object straight into the map its variant is built
//! from, without the dynamic tree in between.
//!
//! Only success is produced here. Anything else (unreadable file, malformed text, a mismatch, a
//! repeated field, an `Error`-shaped document, a target this does not handle) gives up and runs
//! `readJson` then `fromJson`, so their results and errors are the only ones a program can see.
//! Parts of the target without a direct parse (other unions, integer-keyed maps, tuples, `AnyVal`)
//! are parsed as a tree and go through `fromJson`'s own decode.

use std::borrow::Cow;
use std::cell::RefCell;
use std::collections::{HashMap, HashSet};
use std::fmt;
use std::rc::Rc;

use serde::de::{DeserializeSeed, Deserializer, Error as _, MapAccess, SeqAccess, Visitor};

use crate::array::LinArray;
use crate::decode::{
    decode, unwrap_node, Desc, KIND_ARRAY, KIND_BOOL, KIND_FIXED, KIND_FLOAT, KIND_FUNCTION, KIND_INT, KIND_JSON, KIND_MAP,
    KIND_NULL, KIND_OBJECT, KIND_STRING, KIND_STRLIT, KIND_UNION,
};
use crate::map::KEY_KIND_STRING;
use crate::tagged::*;
use crate::typed_decode::{key_bytes, layout_children, typed_value, Layout, NUMBER_LIST, LIST, MAP, RECORD, RECORD_LIST, SUM, UNION};

struct Field {
    name: &'static str,
    node: usize,
    nullable: bool,
    layout: *const Layout,
    offset: u32,
    nkind: u32,
    nested: *const u8,
}

#[derive(Default)]
struct Parser {
    desc: Desc,
    /// Field tables of the record nodes met so far.
    records: RefCell<Vec<(usize, *const Layout, Rc<[Field]>)>>,
    /// The buffer each decode writes its path to; only the two-step form reports one.
    path: RefCell<String>,
}

/// An owned value.
struct Owned(TaggedVal);

impl Owned {
    fn new(tag: u8, payload: u64) -> Self {
        let mut v: TaggedVal = unsafe { std::mem::zeroed() };
        v.tag = tag;
        v.payload = payload;
        Owned(v)
    }

    /// Take over an owned box.
    unsafe fn unbox(boxed: *mut u8) -> Self {
        if boxed.is_null() {
            return Owned::new(TAG_NULL, 0);
        }
        let v = std::ptr::read(boxed as *const TaggedVal);
        lin_tagged_free_box(boxed);
        Owned(v)
    }

    fn ptr(&self) -> *const TaggedVal {
        &self.0
    }
}

impl std::borrow::Borrow<TaggedVal> for Owned {
    fn borrow(&self) -> &TaggedVal {
        &self.0
    }
}

impl Drop for Owned {
    fn drop(&mut self) {
        unsafe { release_tagged_payload_pub(&self.0) }
    }
}

/// How the value at a descriptor node with a given layout is parsed.
enum Shape {
    Record(usize),
    RecordList(usize),
    NumberList(usize),
    List(usize),
    /// A string-keyed map, with its value node.
    Map(usize),
    Sum,
    Union,
    Other,
}

impl Parser {
    /// Whether the node can decode an object (`object`) or a list.
    unsafe fn accepts(&self, node: usize, object: bool) -> bool {
        let n = unwrap_node(&self.desc, node);
        match self.desc.u8_at(n) {
            KIND_OBJECT | KIND_MAP => object,
            KIND_ARRAY | KIND_FIXED => !object,
            KIND_NULL | KIND_BOOL | KIND_STRING | KIND_INT | KIND_FLOAT | KIND_STRLIT | KIND_FUNCTION => false,
            _ => true,
        }
    }

    /// The member of a union node that an object or list is bound to decode as, when only one of
    /// them can, and its layout.
    unsafe fn only_member(&self, node: usize, layout: *const Layout, object: bool) -> Option<(usize, *const Layout)> {
        let n = unwrap_node(&self.desc, node);
        let count = self.desc.u32_at(n + 1) as usize;
        let mut members = (0..count).map(|i| self.desc.u32_at(n + 5 + i * 4) as usize).filter(|&m| self.accepts(m, object));
        let member = members.next()?;
        if members.next().is_some() {
            return None;
        }
        // A layout that is not the union's own is already that of its one member with storage.
        if layout.is_null() || (*layout).kind != UNION {
            return Some((member, layout));
        }
        let mut parts = layout_children(layout)
            .iter()
            .filter(|c| Parser { desc: Desc { base: c.desc }, ..Parser::default() }.accepts(0, object));
        let part = parts.next()?;
        parts.next().is_none().then_some((member, part.layout))
    }

    unsafe fn shape(&self, node: usize, layout: *const Layout) -> Shape {
        if layout.is_null() {
            return Shape::Other;
        }
        let n = unwrap_node(&self.desc, node);
        match (self.desc.u8_at(n), (*layout).kind) {
            (KIND_UNION, SUM) => Shape::Sum,
            (KIND_UNION, _) => Shape::Union,
            (KIND_OBJECT, RECORD) => Shape::Record(n),
            (KIND_ARRAY, RECORD_LIST) => Shape::RecordList(self.desc.u32_at(n + 1) as usize),
            (KIND_ARRAY, NUMBER_LIST) => Shape::NumberList(self.desc.u32_at(n + 1) as usize),
            (KIND_ARRAY, LIST) => Shape::List(self.desc.u32_at(n + 1) as usize),
            (KIND_MAP, MAP) if self.desc.u8_at(n + 6) == 0 => Shape::Map(self.desc.u32_at(n + 1) as usize),
            _ => Shape::Other,
        }
    }

    unsafe fn fields(&self, node: usize, layout: *const Layout) -> Option<Rc<[Field]>> {
        if let Some((_, _, f)) = self.records.borrow().iter().find(|r| r.0 == node && r.1 == layout) {
            return Some(f.clone());
        }
        let parts = layout_children(layout);
        let count = self.desc.u32_at(node + 1) as usize;
        if count != parts.len() || count > u64::BITS as usize {
            return None;
        }
        let mut fields = Vec::with_capacity(count);
        let mut at = node + 5;
        for (name, value) in self.desc.object_fields(node) {
            let nullable = self.desc.u8_at(at + 2 + name.len()) != 0;
            at += 2 + name.len() + 1 + 4;
            let part = parts.iter().find(|c| key_bytes(c.key) == name.as_bytes())?;
            let (offset, nkind, nested) = crate::sealed::record_find_field((*layout).a, name.as_bytes())?;
            fields.push(Field { name, node: value, nullable, layout: part.layout, offset, nkind, nested });
        }
        let fields: Rc<[Field]> = fields.into();
        self.records.borrow_mut().push((node, layout, fields.clone()));
        Some(fields)
    }

    /// `value` checked and converted as `fromJson` does it, in the storage of `layout`.
    unsafe fn finish<E: serde::de::Error>(&self, value: Owned, node: usize, layout: *const Layout, in_map: bool) -> Result<Owned, E> {
        // Every value decoded here lies below the root, which some checks ask of the path.
        let mut path = self.path.borrow_mut();
        path.clear();
        path.push_str("$.");
        let converted = decode(value.ptr() as *const u8, &self.desc, node, &mut path, in_map).map_err(|_| E::custom("mismatch"))?;
        drop(path);
        let value = match converted {
            Some(boxed) => Owned::unbox(boxed),
            None => value,
        };
        if layout.is_null() {
            return Ok(value);
        }
        Ok(Owned::unbox(typed_value(value.ptr(), layout)))
    }

    fn value(&self, node: usize, layout: *const Layout, in_map: bool) -> Value<'_> {
        Value { parser: self, node, layout, top: false, in_map }
    }
}

/// The seed for the value at a descriptor node.
#[derive(Clone, Copy)]
struct Value<'p> {
    parser: &'p Parser,
    node: usize,
    layout: *const Layout,
    top: bool,
    /// Below a map's value, where `fromJson` converts numbers.
    in_map: bool,
}

impl<'de> DeserializeSeed<'de> for Value<'_> {
    type Value = Owned;

    fn deserialize<D: Deserializer<'de>>(self, d: D) -> Result<Owned, D::Error> {
        unsafe {
            match self.parser.shape(self.node, self.layout) {
                Shape::Other if self.layout.is_null() => d.deserialize_any(Shared(self)),
                Shape::Other => self.tree(Dynamic.deserialize(d)?),
                Shape::Sum | Shape::Union => d.deserialize_any(Shared(self)),
                _ => d.deserialize_any(self),
            }
        }
    }
}

impl Value<'_> {
    /// A value parsed as `readJson` parses it, then decoded as `fromJson` decodes it.
    unsafe fn tree<E: serde::de::Error>(self, value: Owned) -> Result<Owned, E> {
        self.parser.finish(value, self.node, self.layout, self.in_map)
    }

    unsafe fn record<'de, A: MapAccess<'de>>(self, node: usize, mut map: A) -> Result<Owned, A::Error> {
        let layout = self.layout;
        let fields = self.parser.fields(node, layout).ok_or_else(|| A::Error::custom("unsupported record"))?;
        let l = &*layout;
        let out = Owned::new(TAG_RECORD, crate::sealed::lin_sealed_alloc(l.extra as usize, l.b, l.a) as u64);
        let record = out.0.payload as *mut u8;
        let mut seen = 0u64;
        let mut next = 0;
        while let Some(key) = map.next_key_seed(Key)? {
            let found = match fields.get(next) {
                Some(f) if f.name == key => Some(next),
                _ => fields.iter().position(|f| f.name == key),
            };
            let Some(i) = found else {
                // An object that may be an `Error` is returned as it is, not decoded.
                if self.top && key == "type" {
                    if is_text(&map.next_value_seed(Dynamic)?, "error") {
                        return Err(A::Error::custom("an Error"));
                    }
                } else {
                    map.next_value_seed(Skip)?;
                }
                continue;
            };
            if seen & (1 << i) != 0 {
                return Err(A::Error::custom("repeated field"));
            }
            seen |= 1 << i;
            next = i + 1;
            let f = &fields[i];
            let value = map.next_value_seed(Nullable(self.parser.value(f.node, f.layout, self.in_map)))?;
            if self.top && f.name == "type" && value.0.tag == TAG_STR {
                let text = &*(value.0.payload as *const crate::string::LinString);
                if text.as_str() == "error" {
                    return Err(A::Error::custom("an Error"));
                }
            }
            if value.0.tag == TAG_NULL {
                if f.nullable || self.parser.desc.u8_at(f.node) == KIND_JSON {
                    continue;
                }
                return Err(A::Error::custom("missing field"));
            }
            crate::sealed::pack_named_field(record.add(f.offset as usize), f.nkind, f.nested, value.ptr());
        }
        if fields.iter().enumerate().any(|(i, f)| seen & (1 << i) == 0 && !f.nullable) {
            return Err(A::Error::custom("missing field"));
        }
        Ok(out)
    }

    unsafe fn list<'de, A: SeqAccess<'de>>(self, mut seq: A) -> Result<Owned, A::Error> {
        let l = &*self.layout;
        let parser = self.parser;
        match parser.shape(self.node, self.layout) {
            Shape::RecordList(elem) => {
                let element = layout_children(self.layout)[0].layout;
                let Shape::Record(node) = parser.shape(elem, element) else {
                    return Err(A::Error::custom("unsupported element"));
                };
                // A nullable element is not a record list.
                if node != unwrap_node(&parser.desc, elem) {
                    return Err(A::Error::custom("unsupported element"));
                }
                let out = Owned::new(TAG_ARRAY, crate::array::lin_sealed_ptr_array_alloc_d(4, l.a, l.b, l.c) as u64);
                let arr = out.0.payload as *mut LinArray;
                while let Some(value) = seq.next_element_seed(parser.value(elem, element, self.in_map))? {
                    if value.0.tag != TAG_RECORD {
                        return Err(A::Error::custom("not a record"));
                    }
                    let value = std::mem::ManuallyDrop::new(value);
                    crate::array::lin_sealed_ptr_array_push_owned(arr, value.0.payload as *mut u8);
                }
                Ok(out)
            }
            Shape::NumberList(elem) => {
                let tag = l.extra as u8;
                let out = Owned::new(TAG_ARRAY, crate::array::number_list_alloc(tag) as u64);
                let arr = out.0.payload as *mut LinArray;
                while let Some(value) = seq.next_element_seed(parser.value(elem, std::ptr::null(), self.in_map))? {
                    // A float in an integer list is `fromJson`'s to convert.
                    if !crate::array::number_list_push(arr, value.0.tag, value.0.payload) {
                        return Err(A::Error::custom("not a number of this list"));
                    }
                }
                crate::array::number_list_fit(arr);
                Ok(out)
            }
            Shape::List(elem) => {
                let element = layout_children(self.layout)[0].layout;
                let out = Owned::new(TAG_ARRAY, crate::array::lin_array_alloc(4) as u64);
                let arr = out.0.payload as *mut LinArray;
                while let Some(value) = seq.next_element_seed(parser.value(elem, element, self.in_map))? {
                    crate::array::lin_push_dyn(arr, value.ptr());
                }
                Ok(out)
            }
            _ => Err(A::Error::custom("not a list")),
        }
    }
}

impl Value<'_> {
    unsafe fn keyed<'de, A: MapAccess<'de>>(self, node: usize, mut map: A) -> Result<Owned, A::Error> {
        let part = layout_children(self.layout)[0].layout;
        let out = empty_map();
        while let Some(key) = map.next_key_seed(Key)? {
            let value = map.next_value_seed(self.parser.value(node, part, true))?;
            map_insert(&out, &key, &value);
        }
        // An object that may be an `Error` is returned as it is, not decoded.
        if self.top && is_error_map(&out) {
            return Err(A::Error::custom("an Error"));
        }
        Ok(out)
    }
}

unsafe fn is_text(value: &Owned, text: &str) -> bool {
    value.0.tag == TAG_STR && (*(value.0.payload as *const crate::string::LinString)).as_str() == text
}

unsafe fn empty_map() -> Owned {
    Owned::new(TAG_MAP, crate::map::lin_map_alloc(0, KEY_KIND_STRING) as u64)
}

/// A repeated key keeps its first position and takes the last value.
unsafe fn map_insert(map: &Owned, key: &str, value: &Owned) {
    let key = crate::fs::make_string(key);
    crate::map::lin_map_set(map.0.payload as *mut crate::map::LinMap, key, value.ptr());
    crate::string::lin_string_release(key);
}

unsafe fn is_error_map(map: &Owned) -> bool {
    let key = crate::fs::make_string("type");
    let value = crate::map::map_value(map.0.payload as *const crate::map::LinMap, key);
    crate::string::lin_string_release(key);
    value.is_some_and(|value| value.tag == TAG_STR && (*(value.payload as *const crate::string::LinString)).as_str() == "error")
}

/// Records, lists and maps parsed directly; any other JSON value here is a mismatch or `null`.
impl<'de> Visitor<'de> for Value<'_> {
    type Value = Owned;

    fn expecting(&self, f: &mut fmt::Formatter) -> fmt::Result {
        f.write_str("a record or list")
    }

    fn visit_unit<E: serde::de::Error>(self) -> Result<Owned, E> {
        unsafe { self.parser.finish(Owned::new(TAG_NULL, 0), self.node, std::ptr::null(), self.in_map) }
    }

    fn visit_map<A: MapAccess<'de>>(self, map: A) -> Result<Owned, A::Error> {
        unsafe {
            match self.parser.shape(self.node, self.layout) {
                Shape::Record(node) => self.record(node, map),
                Shape::Map(node) => self.keyed(node, map),
                _ => Err(A::Error::custom("not a record")),
            }
        }
    }

    fn visit_seq<A: SeqAccess<'de>>(self, seq: A) -> Result<Owned, A::Error> {
        unsafe { self.list(seq) }
    }
}

/// A part of the target with no layout: a scalar, or a tree `fromJson` shares as it is.
struct Shared<'p>(Value<'p>);

impl Shared<'_> {
    /// Whether the scalar `value` is already what `fromJson` returns for this node: its kind, and in
    /// range. Such a value needs no decode.
    fn is_exact(&self, value: &Owned) -> bool {
        let Value { parser, node, layout, in_map, .. } = self.0;
        if !layout.is_null() {
            return false;
        }
        let desc = &parser.desc;
        unsafe {
            match (desc.u8_at(node), value.0.tag) {
                (KIND_BOOL, TAG_BOOL) | (KIND_STRING, TAG_STR) => true,
                // Under a map a narrower float is converted.
                (KIND_FLOAT, TAG_FLOAT64) => !in_map || desc.u8_at(node + 1) == 8,
                (KIND_INT, TAG_INT32 | TAG_INT64) => {
                    // A literal type (marked in the sign byte) is `fromJson`'s to check.
                    let signed = desc.u8_at(node + 2);
                    signed < 2 && fits(value.0.payload as i64, desc.u8_at(node + 1), signed != 0)
                }
                _ => false,
            }
        }
    }

    fn tree_of_map<'de, A: MapAccess<'de>>(self, map: A) -> Result<Owned, A::Error> {
        let value = Dynamic.visit_map(map)?;
        unsafe { self.0.tree(value) }
    }

    fn scalar<E: serde::de::Error>(self, value: Owned) -> Result<Owned, E> {
        if self.is_exact(&value) {
            return Ok(value);
        }
        unsafe { self.0.parser.finish(value, self.0.node, self.0.layout, self.0.in_map) }
    }
}

impl<'de> Visitor<'de> for Shared<'_> {
    type Value = Owned;

    fn expecting(&self, f: &mut fmt::Formatter) -> fmt::Result {
        f.write_str("a JSON value")
    }

    fn visit_unit<E: serde::de::Error>(self) -> Result<Owned, E> {
        let value = Dynamic.visit_unit()?;
        self.scalar(value)
    }

    fn visit_bool<E: serde::de::Error>(self, v: bool) -> Result<Owned, E> {
        let value = Dynamic.visit_bool(v)?;
        self.scalar(value)
    }

    fn visit_i64<E: serde::de::Error>(self, v: i64) -> Result<Owned, E> {
        let value = Dynamic.visit_i64(v)?;
        self.scalar(value)
    }

    fn visit_u64<E: serde::de::Error>(self, v: u64) -> Result<Owned, E> {
        let value = Dynamic.visit_u64(v)?;
        self.scalar(value)
    }

    fn visit_f64<E: serde::de::Error>(self, v: f64) -> Result<Owned, E> {
        let value = Dynamic.visit_f64(v)?;
        self.scalar(value)
    }

    fn visit_str<E: serde::de::Error>(self, v: &str) -> Result<Owned, E> {
        let value = Dynamic.visit_str(v)?;
        self.scalar(value)
    }

    fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<Owned, A::Error> {
        unsafe {
            match self.0.parser.shape(self.0.node, self.0.layout) {
                Shape::Sum => {}
                Shape::Union => {
                    if let Some((node, layout)) = self.0.parser.only_member(self.0.node, self.0.layout, true) {
                        return Value { node, layout, ..self.0 }.visit_map(map);
                    }
                    return self.tree_of_map(map);
                }
                _ => return self.tree_of_map(map),
            }
            let entries = empty_map();
            while let Some(key) = map.next_key_seed(Key)? {
                map_insert(&entries, &key, &map.next_value_seed(Dynamic)?);
            }
            if self.0.top && is_error_map(&entries) {
                return Err(A::Error::custom("an Error"));
            }
            self.scalar(entries)
        }
    }

    fn visit_seq<A: SeqAccess<'de>>(self, seq: A) -> Result<Owned, A::Error> {
        unsafe {
            if let Shape::Union = self.0.parser.shape(self.0.node, self.0.layout) {
                if let Some((node, layout)) = self.0.parser.only_member(self.0.node, self.0.layout, false) {
                    return Value { node, layout, ..self.0 }.visit_seq(seq);
                }
            }
            let value = Dynamic.visit_seq(seq)?;
            self.0.tree(value)
        }
    }
}

/// Whether an integer target of `width` bytes holds `v`.
fn fits(v: i64, width: u8, signed: bool) -> bool {
    let spare = 64 - 8 * width as u32;
    match (signed, spare) {
        (true, _) => (v << spare) >> spare == v,
        (false, 0) => v >= 0,
        (false, _) => v >> (64 - spare) == 0,
    }
}

/// A value as `readJson` builds it.
struct Dynamic;

impl<'de> DeserializeSeed<'de> for Dynamic {
    type Value = Owned;

    fn deserialize<D: Deserializer<'de>>(self, d: D) -> Result<Owned, D::Error> {
        d.deserialize_any(self)
    }
}

impl<'de> Visitor<'de> for Dynamic {
    type Value = Owned;

    fn expecting(&self, f: &mut fmt::Formatter) -> fmt::Result {
        f.write_str("a JSON value")
    }

    fn visit_unit<E>(self) -> Result<Owned, E> {
        Ok(Owned::new(TAG_NULL, 0))
    }

    fn visit_bool<E>(self, v: bool) -> Result<Owned, E> {
        Ok(Owned::new(TAG_BOOL, v as u64))
    }

    fn visit_i64<E>(self, v: i64) -> Result<Owned, E> {
        let tag = if i32::try_from(v).is_ok() { TAG_INT32 } else { TAG_INT64 };
        Ok(Owned::new(tag, v as u64))
    }

    fn visit_u64<E: serde::de::Error>(self, v: u64) -> Result<Owned, E> {
        match i64::try_from(v) {
            Ok(v) => self.visit_i64(v),
            Err(_) => self.visit_f64(v as f64),
        }
    }

    fn visit_f64<E>(self, v: f64) -> Result<Owned, E> {
        Ok(Owned::new(TAG_FLOAT64, v.to_bits()))
    }

    fn visit_str<E>(self, v: &str) -> Result<Owned, E> {
        Ok(unsafe { Owned::new(TAG_STR, crate::fs::make_string(v) as u64) })
    }

    fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<Owned, A::Error> {
        let mut entries: Vec<(Cow<'de, str>, Owned)> = Vec::with_capacity(8);
        while let Some(key) = map.next_key_seed(Key)? {
            entries.push((key, map.next_value_seed(Dynamic)?));
        }
        keep_first_positions(&mut entries);
        let (tag, payload) = unsafe { crate::json::object_from_entries(&entries) };
        // The record takes over each value's reference.
        for (_, value) in entries {
            std::mem::forget(value);
        }
        Ok(Owned::new(tag, payload))
    }

    fn visit_seq<A: SeqAccess<'de>>(self, mut seq: A) -> Result<Owned, A::Error> {
        let mut items = Vec::new();
        while let Some(item) = seq.next_element_seed(Dynamic)? {
            items.push(item);
        }
        unsafe {
            let array = crate::array::lin_array_alloc(items.len().max(4) as u64);
            for item in items {
                // The array takes over the payload's reference.
                crate::array::lin_array_push_tagged(array, std::mem::ManuallyDrop::new(item).ptr() as *const u8);
            }
            Ok(Owned::new(TAG_ARRAY, array as u64))
        }
    }
}

/// Leave one entry for each key: in the place where the key first came, with its last value.
fn keep_first_positions(entries: &mut Vec<(Cow<'_, str>, Owned)>) {
    let repeated = if entries.len() <= 16 {
        entries.iter().enumerate().any(|(i, e)| entries[..i].iter().any(|earlier| earlier.0 == e.0))
    } else {
        let mut seen = HashSet::with_capacity(entries.len());
        !entries.iter().all(|e| seen.insert(&*e.0))
    };
    if !repeated {
        return;
    }
    let mut at: HashMap<Cow<str>, usize> = HashMap::new();
    let mut kept: Vec<(Cow<str>, Owned)> = Vec::new();
    for (key, value) in entries.drain(..) {
        match at.get(&key) {
            Some(&i) => kept[i].1 = value,
            None => {
                at.insert(key.clone(), kept.len());
                kept.push((key, value));
            }
        }
    }
    *entries = kept;
}

/// The text of one JSON document as an owned boxed value, null for `null`.
pub(crate) unsafe fn parse_dynamic(content: &str) -> Result<*mut u8, serde_json::Error> {
    let mut de = serde_json::Deserializer::from_str(content);
    let value = Dynamic.deserialize(&mut de)?;
    de.end()?;
    if value.0.tag == TAG_NULL {
        return Ok(std::ptr::null_mut());
    }
    let value = std::mem::ManuallyDrop::new(value);
    Ok(alloc_tagged(value.0.tag, value.0.payload))
}

/// A field value: `null` is left for the record to judge.
struct Nullable<'p>(Value<'p>);

impl<'de> DeserializeSeed<'de> for Nullable<'_> {
    type Value = Owned;

    fn deserialize<D: Deserializer<'de>>(self, d: D) -> Result<Owned, D::Error> {
        d.deserialize_option(self)
    }
}

impl<'de> Visitor<'de> for Nullable<'_> {
    type Value = Owned;

    fn expecting(&self, f: &mut fmt::Formatter) -> fmt::Result {
        f.write_str("a JSON value")
    }

    fn visit_none<E: serde::de::Error>(self) -> Result<Owned, E> {
        Ok(Owned::new(TAG_NULL, 0))
    }

    fn visit_some<D: Deserializer<'de>>(self, d: D) -> Result<Owned, D::Error> {
        self.0.deserialize(d)
    }
}

/// An object key.
struct Key;

impl<'de> DeserializeSeed<'de> for Key {
    type Value = Cow<'de, str>;

    fn deserialize<D: Deserializer<'de>>(self, d: D) -> Result<Self::Value, D::Error> {
        d.deserialize_str(self)
    }
}

impl<'de> Visitor<'de> for Key {
    type Value = Cow<'de, str>;

    fn expecting(&self, f: &mut fmt::Formatter) -> fmt::Result {
        f.write_str("a key")
    }

    fn visit_borrowed_str<E: serde::de::Error>(self, v: &'de str) -> Result<Self::Value, E> {
        Ok(Cow::Borrowed(v))
    }

    fn visit_str<E: serde::de::Error>(self, v: &str) -> Result<Self::Value, E> {
        Ok(Cow::Owned(v.to_owned()))
    }
}

/// An unread value, parsed as fully as `readJson` parses it (strings unescaped, numbers in range,
/// nesting bounded) so that the same texts are malformed.
struct Skip;

impl<'de> DeserializeSeed<'de> for Skip {
    type Value = ();

    fn deserialize<D: Deserializer<'de>>(self, d: D) -> Result<(), D::Error> {
        d.deserialize_any(self)
    }
}

impl<'de> Visitor<'de> for Skip {
    type Value = ();

    fn expecting(&self, f: &mut fmt::Formatter) -> fmt::Result {
        f.write_str("a JSON value")
    }

    fn visit_unit<E>(self) -> Result<(), E> {
        Ok(())
    }
    fn visit_bool<E>(self, _: bool) -> Result<(), E> {
        Ok(())
    }
    fn visit_i64<E>(self, _: i64) -> Result<(), E> {
        Ok(())
    }
    fn visit_u64<E>(self, _: u64) -> Result<(), E> {
        Ok(())
    }
    fn visit_f64<E>(self, _: f64) -> Result<(), E> {
        Ok(())
    }
    fn visit_str<E>(self, _: &str) -> Result<(), E> {
        Ok(())
    }

    fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<(), A::Error> {
        while map.next_key_seed(Key)?.is_some() {
            map.next_value_seed(Skip)?;
        }
        Ok(())
    }

    fn visit_seq<A: SeqAccess<'de>>(self, mut seq: A) -> Result<(), A::Error> {
        while seq.next_element_seed(Skip)?.is_some() {}
        Ok(())
    }
}

/// An owned box holding the decoded `T`, or `None` to leave the document to the two-step form.
unsafe fn parse(content: &str, desc: *const u8, layout: *const Layout) -> Option<*mut u8> {
    let parser = Parser { desc: Desc { base: desc }, ..Parser::default() };
    if matches!(parser.shape(0, layout), Shape::Other) {
        return None;
    }
    let mut de = serde_json::Deserializer::from_str(content);
    let seed = Value { top: true, ..parser.value(0, layout, false) };
    let value = seed.deserialize(&mut de).ok()?;
    de.end().ok()?;
    if value.0.tag == TAG_NULL {
        return None;
    }
    let value = std::mem::ManuallyDrop::new(value);
    Some(alloc_tagged(value.0.tag, value.0.payload))
}

/// `lin_from_json_typed(lin_parse_json(text), desc, layout)`.
#[no_mangle]
pub unsafe extern "C-unwind" fn lin_parse_json_typed(text: *const u8, desc: *const u8, layout: *const Layout) -> *mut u8 {
    if let Some(value) = crate::fs::resolve_lin_str(text).and_then(|content| parse(&content, desc, layout)) {
        return value;
    }
    let tree = crate::json::lin_parse_json(text);
    let out = crate::typed_decode::lin_from_json_typed(tree, desc, layout);
    lin_tagged_release(tree);
    out
}

/// `lin_from_json_typed(lin_fs_read_json(path), desc, layout)`.
#[no_mangle]
pub unsafe extern "C-unwind" fn lin_read_json_typed(path: *const u8, desc: *const u8, layout: *const Layout) -> *mut u8 {
    let content = crate::fs::resolve_lin_str(path).and_then(|p| crate::out_of_memory::recoverable(|| std::fs::read_to_string(p)).ok());
    let tree = match content {
        Some(content) => {
            if let Some(value) = parse(&content, desc, layout) {
                return value;
            }
            crate::json::parse_json_document(&content)
        }
        None => crate::json::lin_fs_read_json(path),
    };
    let out = crate::typed_decode::lin_from_json_typed(tree, desc, layout);
    lin_tagged_release(tree);
    out
}
