//! A parsed document that is only tested with `is` before `T.fromJson` decodes it (`json_source_fuse`).
//!
//! The text is checked and kept instead of being parsed into a tree. An object is held as a map of
//! the fields the tests name, in which strings and nulls are themselves and every other value is
//! `true`: enough to answer a test of which of them the document has and of their string values. A
//! list is held as a map with none of them, and a scalar document is parsed as it always was. The
//! decode reads the kept text, and any other use first turns the held box into the parsed tree.

use std::borrow::Cow;
use std::fmt;

use serde::de::{DeserializeSeed, Deserializer, MapAccess, SeqAccess, Visitor};

use crate::fs::{borrow_lin_str, make_string};
use crate::map::{LinMap, KEY_KIND_STRING};
use crate::string::{lin_string_release, LinString};
use crate::tagged::*;

/// The entry holding the text; no test names it.
const TEXT: &str = "\0json text";

/// Reads one value, discarding it, with the same checks as a parse.
struct Skip;

/// What a held map stores for a field's value.
enum Kind {
    Null,
    Str(String),
    Other,
}

struct Field;

/// An object's fields, a list, or a scalar.
enum Document {
    Object(Vec<(String, Kind)>),
    List,
    Scalar,
}

/// The names the tests ask for, each as a little-endian `u32` length and its bytes.
#[derive(Clone, Copy)]
struct Top<'n>(&'n [u8]);

impl Top<'_> {
    fn wants(self, key: &str) -> bool {
        let mut rest = self.0;
        while let Some((len, tail)) = rest.split_first_chunk::<4>() {
            let (name, tail) = tail.split_at(u32::from_le_bytes(*len) as usize);
            if name == key.as_bytes() {
                return true;
            }
            rest = tail;
        }
        false
    }
}

/// A key, borrowed from the text where it has no escapes.
struct Key;

fn skip_entries<'de, A: MapAccess<'de>>(mut map: A) -> Result<(), A::Error> {
    while map.next_key_seed(Skip)?.is_some() {
        map.next_value_seed(Skip)?;
    }
    Ok(())
}

fn skip_elements<'de, A: SeqAccess<'de>>(mut seq: A) -> Result<(), A::Error> {
    while seq.next_element_seed(Skip)?.is_some() {}
    Ok(())
}

macro_rules! seed {
    ($name:ident, $value:ty) => {
        impl<'de> DeserializeSeed<'de> for $name {
            type Value = $value;

            fn deserialize<D: Deserializer<'de>>(self, d: D) -> Result<Self::Value, D::Error> {
                d.deserialize_any(self)
            }
        }
    };
}

seed!(Skip, ());
seed!(Field, Kind);
impl<'de> DeserializeSeed<'de> for Top<'_> {
    type Value = Document;

    fn deserialize<D: Deserializer<'de>>(self, d: D) -> Result<Document, D::Error> {
        d.deserialize_any(self)
    }
}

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

    fn visit_borrowed_str<E>(self, v: &'de str) -> Result<Self::Value, E> {
        Ok(Cow::Borrowed(v))
    }
    fn visit_str<E>(self, v: &str) -> Result<Self::Value, E> {
        Ok(Cow::Owned(v.to_owned()))
    }
}

macro_rules! scalars {
    ($value:expr) => {
        fn visit_bool<E>(self, _: bool) -> Result<Self::Value, E> {
            Ok($value)
        }
        fn visit_i64<E>(self, _: i64) -> Result<Self::Value, E> {
            Ok($value)
        }
        fn visit_u64<E>(self, _: u64) -> Result<Self::Value, E> {
            Ok($value)
        }
        fn visit_f64<E>(self, _: f64) -> Result<Self::Value, E> {
            Ok($value)
        }
    };
}

impl<'de> Visitor<'de> for Skip {
    type Value = ();

    fn expecting(&self, f: &mut fmt::Formatter) -> fmt::Result {
        f.write_str("a JSON value")
    }

    scalars!(());

    fn visit_unit<E>(self) -> Result<(), E> {
        Ok(())
    }
    fn visit_str<E>(self, _: &str) -> Result<(), E> {
        Ok(())
    }
    fn visit_seq<A: SeqAccess<'de>>(self, seq: A) -> Result<(), A::Error> {
        skip_elements(seq)
    }
    fn visit_map<A: MapAccess<'de>>(self, map: A) -> Result<(), A::Error> {
        skip_entries(map)
    }
}

impl<'de> Visitor<'de> for Field {
    type Value = Kind;

    fn expecting(&self, f: &mut fmt::Formatter) -> fmt::Result {
        f.write_str("a JSON value")
    }

    scalars!(Kind::Other);

    fn visit_unit<E>(self) -> Result<Kind, E> {
        Ok(Kind::Null)
    }
    fn visit_str<E>(self, v: &str) -> Result<Kind, E> {
        Ok(Kind::Str(v.to_owned()))
    }
    fn visit_seq<A: SeqAccess<'de>>(self, seq: A) -> Result<Kind, A::Error> {
        skip_elements(seq).map(|()| Kind::Other)
    }
    fn visit_map<A: MapAccess<'de>>(self, map: A) -> Result<Kind, A::Error> {
        skip_entries(map).map(|()| Kind::Other)
    }
}

impl<'de> Visitor<'de> for Top<'_> {
    type Value = Document;

    fn expecting(&self, f: &mut fmt::Formatter) -> fmt::Result {
        f.write_str("a JSON value")
    }

    scalars!(Document::Scalar);

    fn visit_unit<E>(self) -> Result<Document, E> {
        Ok(Document::Scalar)
    }
    fn visit_str<E>(self, _: &str) -> Result<Document, E> {
        Ok(Document::Scalar)
    }
    fn visit_seq<A: SeqAccess<'de>>(self, seq: A) -> Result<Document, A::Error> {
        skip_elements(seq).map(|()| Document::List)
    }
    fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<Document, A::Error> {
        let mut fields = Vec::new();
        while let Some(key) = map.next_key_seed(Key)? {
            if self.wants(&key) {
                fields.push((key.into_owned(), map.next_value_seed(Field)?));
            } else {
                map.next_value_seed(Skip)?;
            }
        }
        Ok(Document::Object(fields))
    }
}

unsafe fn put_entry(map: *mut LinMap, key: &str, tag: u8, payload: u64) {
    let mut value: TaggedVal = std::mem::zeroed();
    value.tag = tag;
    value.payload = payload;
    let key = make_string(key);
    crate::map::lin_map_set(map, key, &value);
    lin_string_release(key);
}

unsafe fn put_text_entry(map: *mut LinMap, key: &str, text: &str) {
    let text = make_string(text);
    put_entry(map, key, TAG_STR, text as u64);
    lin_string_release(text);
}

/// The held form of `content`, or what `readJson` gives for it when it is not held.
unsafe fn held_box(content: &str, names: &[u8]) -> *mut u8 {
    let mut de = serde_json::Deserializer::from_str(content);
    let fields = match Top(names).deserialize(&mut de).and_then(|document| de.end().map(|()| document)) {
        Ok(Document::Object(fields)) => fields,
        Ok(Document::List) => Vec::new(),
        _ => return crate::json::parse_json_document(content),
    };
    let map = crate::map::lin_map_alloc(fields.len() as u32 + 1, KEY_KIND_STRING);
    for (key, kind) in &fields {
        match kind {
            Kind::Null => put_entry(map, key, TAG_NULL, 0),
            Kind::Str(text) => put_text_entry(map, key, text),
            Kind::Other => put_entry(map, key, TAG_BOOL, 1),
        }
    }
    put_text_entry(map, TEXT, content);
    alloc_tagged(TAG_MAP, map as u64)
}

/// The text a held box keeps.
unsafe fn held_text(value: *const u8) -> Option<*const LinString> {
    let value = (value as *const TaggedVal).as_ref()?;
    if value.tag != TAG_MAP {
        return None;
    }
    let key = make_string(TEXT);
    let text = crate::map::map_value(value.payload as *const LinMap, key);
    lin_string_release(key);
    text.filter(|text| text.tag == TAG_STR).map(|text| text.payload as *const LinString)
}

/// `lin_fs_read_json(path)`, held.
#[no_mangle]
pub unsafe extern "C-unwind" fn lin_json_hold_file(path: *const u8, names: *const u8, len: usize) -> *mut u8 {
    let content = crate::fs::resolve_lin_str(path).and_then(|p| crate::out_of_memory::recoverable(|| std::fs::read_to_string(p)).ok());
    match content {
        Some(content) => held_box(&content, std::slice::from_raw_parts(names, len)),
        None => crate::json::lin_fs_read_json(path),
    }
}

/// `lin_parse_json(text)`, held.
#[no_mangle]
pub unsafe extern "C-unwind" fn lin_json_hold_text(text: *const u8, names: *const u8, len: usize) -> *mut u8 {
    match borrow_lin_str(text) {
        Some(content) => held_box(content, std::slice::from_raw_parts(names, len)),
        None => crate::json::lin_parse_json(text),
    }
}

/// Turn a held box into the parsed tree, in place; any other value is left as it is.
#[no_mangle]
pub unsafe extern "C-unwind" fn lin_json_unhold(value: *mut u8) {
    let Some(text) = held_text(value) else { return };
    let content = borrow_lin_str(text as *const u8).unwrap_or_default();
    let tree = crate::json::parse_json_document(content);
    release_tagged_payload_pub(&*(value as *const TaggedVal));
    std::ptr::copy_nonoverlapping(tree as *const TaggedVal, value as *mut TaggedVal, 1);
    lin_tagged_free_box(tree);
}

/// `lin_from_json_typed` of what a held box stands for.
#[no_mangle]
pub unsafe extern "C-unwind" fn lin_json_held_decode(
    value: *const u8,
    desc: *const u8,
    layout: *const crate::typed_decode::Layout,
) -> *mut u8 {
    match held_text(value) {
        Some(text) => crate::json_typed::lin_parse_json_typed(text as *const u8, desc, layout),
        None => crate::typed_decode::lin_from_json_typed(value, desc, layout),
    }
}
