//! `T.fromJson(readJson(path))` in one pass: records and lists are parsed straight into `T`'s
//! storage, without the dynamic tree in between.
//!
//! Only success is produced here. Anything else (unreadable file, malformed text, a mismatch, a
//! repeated field, an `Error`-shaped document, a target this does not handle) gives up and runs
//! `readJson` then `fromJson`, so their results and errors are the only ones a program can see.
//! Parts of the target without a direct parse (unions, maps, tuples, `AnyVal`) are parsed as a tree
//! and go through `fromJson`'s own decode.

use std::borrow::Cow;
use std::cell::RefCell;
use std::fmt;
use std::rc::Rc;

use serde::de::{DeserializeSeed, Deserializer, Error as _, MapAccess, SeqAccess, Visitor};
use serde::Deserialize;

use crate::array::LinArray;
use crate::decode::{decode, unwrap_node, Desc, KIND_ARRAY, KIND_NULL, KIND_OBJECT, KIND_UNION, KIND_JSON};
use crate::tagged::*;
use crate::typed_decode::{key_bytes, layout_children, typed_value, Layout, NUMBER_LIST, LIST, RECORD, RECORD_LIST};

struct Field {
    name: &'static str,
    node: usize,
    nullable: bool,
    layout: *const Layout,
    offset: u32,
    nkind: u32,
    nested: *const u8,
}

struct Parser {
    desc: Desc,
    /// Field tables of the record nodes met so far.
    records: RefCell<Vec<(usize, *const Layout, Rc<[Field]>)>>,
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
    Other,
}

impl Parser {
    /// The single non-null member of a `T | Null` node, else the node itself.
    unsafe fn member(&self, node: usize) -> usize {
        let n = unwrap_node(&self.desc, node);
        if self.desc.u8_at(n) != KIND_UNION || self.desc.u32_at(n + 1) != 2 {
            return n;
        }
        let a = unwrap_node(&self.desc, self.desc.u32_at(n + 5) as usize);
        let b = unwrap_node(&self.desc, self.desc.u32_at(n + 9) as usize);
        match (self.desc.u8_at(a) == KIND_NULL, self.desc.u8_at(b) == KIND_NULL) {
            (true, false) => b,
            (false, true) => a,
            _ => n,
        }
    }

    unsafe fn shape(&self, node: usize, layout: *const Layout) -> Shape {
        if layout.is_null() {
            return Shape::Other;
        }
        let n = self.member(node);
        match (self.desc.u8_at(n), (*layout).kind) {
            (KIND_OBJECT, RECORD) => Shape::Record(n),
            (KIND_ARRAY, RECORD_LIST) => Shape::RecordList(self.desc.u32_at(n + 1) as usize),
            (KIND_ARRAY, NUMBER_LIST) => Shape::NumberList(self.desc.u32_at(n + 1) as usize),
            (KIND_ARRAY, LIST) => Shape::List(self.desc.u32_at(n + 1) as usize),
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
    unsafe fn finish<E: serde::de::Error>(&self, value: Owned, node: usize, layout: *const Layout) -> Result<Owned, E> {
        // Every value decoded here lies below the root, which some checks ask of the path.
        let mut path = String::from("$.");
        let converted = decode(value.ptr() as *const u8, &self.desc, node, &mut path, false).map_err(|_| E::custom("mismatch"))?;
        let value = match converted {
            Some(boxed) => Owned::unbox(boxed),
            None => value,
        };
        if layout.is_null() {
            return Ok(value);
        }
        Ok(Owned::unbox(typed_value(value.ptr(), layout)))
    }

    fn value(&self, node: usize, layout: *const Layout) -> Value<'_> {
        Value { parser: self, node, layout, top: false }
    }
}

/// The seed for the value at a descriptor node.
#[derive(Clone, Copy)]
struct Value<'p> {
    parser: &'p Parser,
    node: usize,
    layout: *const Layout,
    top: bool,
}

impl<'de> DeserializeSeed<'de> for Value<'_> {
    type Value = Owned;

    fn deserialize<D: Deserializer<'de>>(self, d: D) -> Result<Owned, D::Error> {
        unsafe {
            match self.parser.shape(self.node, self.layout) {
                Shape::Other if self.layout.is_null() => d.deserialize_any(Shared(self)),
                Shape::Other => self.tree(serde_json::Value::deserialize(d)?),
                _ => d.deserialize_any(self),
            }
        }
    }
}

impl Value<'_> {
    unsafe fn tree<E: serde::de::Error>(self, tree: serde_json::Value) -> Result<Owned, E> {
        let value = Owned::unbox(crate::json::json_to_tagged(&tree));
        self.parser.finish(value, self.node, self.layout)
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
                    let tree: serde_json::Value = map.next_value()?;
                    if tree == "error" {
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
            let value = map.next_value_seed(Nullable(self.parser.value(f.node, f.layout)))?;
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
                while let Some(value) = seq.next_element_seed(parser.value(elem, element))? {
                    if value.0.tag != TAG_RECORD {
                        return Err(A::Error::custom("not a record"));
                    }
                    let value = std::mem::ManuallyDrop::new(value);
                    crate::array::lin_sealed_ptr_array_push_owned(arr, value.0.payload as *mut u8);
                }
                Ok(out)
            }
            Shape::NumberList(elem) => {
                let out = Owned::new(TAG_ARRAY, crate::array::lin_array_alloc(4) as u64);
                let arr = out.0.payload as *mut LinArray;
                while let Some(value) = seq.next_element_seed(parser.value(elem, std::ptr::null()))? {
                    // A float in an integer list is `fromJson`'s to convert.
                    if matches!(value.0.tag, TAG_FLOAT64) && !matches!(l.extra as u8, TAG_FLOAT32 | TAG_FLOAT64) {
                        return Err(A::Error::custom("a float in an integer list"));
                    }
                    crate::array::lin_push_dyn(arr, value.ptr());
                }
                let flat = crate::array::lin_array_as_flat(arr, l.extra as u8);
                Ok(Owned::new(TAG_ARRAY, flat as u64))
            }
            Shape::List(elem) => {
                let element = layout_children(self.layout)[0].layout;
                let out = Owned::new(TAG_ARRAY, crate::array::lin_array_alloc(4) as u64);
                let arr = out.0.payload as *mut LinArray;
                while let Some(value) = seq.next_element_seed(parser.value(elem, element))? {
                    crate::array::lin_push_dyn(arr, value.ptr());
                }
                Ok(out)
            }
            _ => Err(A::Error::custom("not a list")),
        }
    }
}

/// Records and lists parsed directly; any other JSON value here is a mismatch or `null`.
impl<'de> Visitor<'de> for Value<'_> {
    type Value = Owned;

    fn expecting(&self, f: &mut fmt::Formatter) -> fmt::Result {
        f.write_str("a record or list")
    }

    fn visit_unit<E: serde::de::Error>(self) -> Result<Owned, E> {
        unsafe { self.parser.finish(Owned::new(TAG_NULL, 0), self.node, std::ptr::null()) }
    }

    fn visit_map<A: MapAccess<'de>>(self, map: A) -> Result<Owned, A::Error> {
        unsafe {
            match self.parser.shape(self.node, self.layout) {
                Shape::Record(node) => self.record(node, map),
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
    unsafe fn scalar<E: serde::de::Error>(self, value: Owned) -> Result<Owned, E> {
        self.0.parser.finish(value, self.0.node, std::ptr::null())
    }

    unsafe fn string(text: &str) -> Owned {
        Owned::new(TAG_STR, crate::fs::make_string(text) as u64)
    }
}

impl<'de> Visitor<'de> for Shared<'_> {
    type Value = Owned;

    fn expecting(&self, f: &mut fmt::Formatter) -> fmt::Result {
        f.write_str("a JSON value")
    }

    fn visit_unit<E: serde::de::Error>(self) -> Result<Owned, E> {
        unsafe { self.scalar(Owned::new(TAG_NULL, 0)) }
    }

    fn visit_bool<E: serde::de::Error>(self, v: bool) -> Result<Owned, E> {
        unsafe { self.scalar(Owned::new(TAG_BOOL, v as u64)) }
    }

    fn visit_i64<E: serde::de::Error>(self, v: i64) -> Result<Owned, E> {
        let tag = if i32::try_from(v).is_ok() { TAG_INT32 } else { TAG_INT64 };
        unsafe { self.scalar(Owned::new(tag, v as u64)) }
    }

    fn visit_u64<E: serde::de::Error>(self, v: u64) -> Result<Owned, E> {
        match i64::try_from(v) {
            Ok(v) => self.visit_i64(v),
            Err(_) => self.visit_f64(v as f64),
        }
    }

    fn visit_f64<E: serde::de::Error>(self, v: f64) -> Result<Owned, E> {
        unsafe { self.scalar(Owned::new(TAG_FLOAT64, v.to_bits())) }
    }

    fn visit_str<E: serde::de::Error>(self, v: &str) -> Result<Owned, E> {
        unsafe {
            let value = Self::string(v);
            self.scalar(value)
        }
    }

    fn visit_map<A: MapAccess<'de>>(self, map: A) -> Result<Owned, A::Error> {
        let tree = serde_json::Value::deserialize(serde::de::value::MapAccessDeserializer::new(map))?;
        unsafe { self.0.tree(tree) }
    }

    fn visit_seq<A: SeqAccess<'de>>(self, seq: A) -> Result<Owned, A::Error> {
        let tree = serde_json::Value::deserialize(serde::de::value::SeqAccessDeserializer::new(seq))?;
        unsafe { self.0.tree(tree) }
    }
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
    let parser = Parser { desc: Desc { base: desc }, records: RefCell::new(Vec::new()) };
    if !matches!(parser.shape(0, layout), Shape::Record(_) | Shape::RecordList(_) | Shape::NumberList(_) | Shape::List(_)) {
        return None;
    }
    let mut de = serde_json::Deserializer::from_str(content);
    let seed = Value { top: true, ..parser.value(0, layout) };
    let value = seed.deserialize(&mut de).ok()?;
    de.end().ok()?;
    if value.0.tag == TAG_NULL {
        return None;
    }
    let value = std::mem::ManuallyDrop::new(value);
    Some(alloc_tagged(value.0.tag, value.0.payload))
}

/// `lin_from_json_typed(lin_fs_read_json(path), desc, layout)`.
#[no_mangle]
pub unsafe extern "C-unwind" fn lin_read_json_typed(path: *const u8, desc: *const u8, layout: *const Layout) -> *mut u8 {
    let content = crate::fs::resolve_lin_str(path).and_then(|p| std::fs::read_to_string(p).ok());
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
