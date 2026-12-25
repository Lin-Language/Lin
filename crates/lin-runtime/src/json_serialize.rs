//! JSON text written straight from Lin values, for `writeJson`: no intermediate
//! `serde_json::Value` tree. Object keys are written in byte order. The text is what `serde_json`
//! writes for the same value.

use std::borrow::Cow;
use std::cell::RefCell;
use std::collections::HashMap;
use std::rc::Rc;

use crate::array::{LinArray, SEALED_ARRAY_TAG, SEALED_PTR_ARRAY_TAG};
use crate::map::LinMap;
use crate::sealed::{NKind, SEALED_HEADER};
use crate::string::{json_escape_at, push_json_short, LinString, SHORT_STRING};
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
                let key = if (*map).key_unsigned() { raw.to_string() } else { (raw as i64).to_string() };
                (Cow::Owned(key), crate::map::map_value_int(map, raw as i64).unwrap_unchecked())
            } else {
                let key = raw as *const LinString;
                let name = if key.is_null() { "" } else { (*key).as_str() };
                (Cow::Borrowed(name), crate::map::map_value(map, key).unwrap_unchecked())
            }
        })
        .collect()
}

struct Writer {
    out: String,
    pretty: bool,
    depth: usize,
    shapes: Shapes,
}

/// What `serde_json` writes for a float: `null` when it is not finite.
fn push_float(out: &mut String, f: f64) {
    // SAFETY: `serde_json` writes ASCII for a number.
    let bytes = unsafe { out.as_mut_vec() };
    let _ = serde_json::to_writer(bytes, &f);
}

/// `st` quoted and escaped as `serde_json` does it.
fn push_string(out: &mut String, st: &str) {
    out.reserve(st.len() + 2);
    if st.len() <= SHORT_STRING && push_json_short(out, st.as_bytes()) {
        return;
    }
    out.push('"');
    let bytes = st.as_bytes();
    let mut plain = 0;
    while let Some(at) = json_escape_at(&bytes[plain..]) {
        let at = plain + at;
        out.push_str(&st[plain..at]);
        match bytes[at] {
            b'"' => out.push_str("\\\""),
            b'\\' => out.push_str("\\\\"),
            b'\n' => out.push_str("\\n"),
            b'\r' => out.push_str("\\r"),
            b'\t' => out.push_str("\\t"),
            0x08 => out.push_str("\\b"),
            0x0c => out.push_str("\\f"),
            b => {
                const HEX: &[u8; 16] = b"0123456789abcdef";
                out.push_str("\\u00");
                out.push(HEX[usize::from(b >> 4)] as char);
                out.push(HEX[usize::from(b & 15)] as char);
            }
        }
        plain = at + 1;
    }
    out.push_str(&st[plain..]);
    out.push('"');
}

impl Writer {
    fn emit_int(&mut self, n: impl itoa::Integer) {
        self.out.push_str(itoa::Buffer::new().format(n));
    }

    fn emit_null(&mut self) {
        self.out.push_str("null");
    }

    fn emit_boolean(&mut self, b: bool) {
        self.out.push_str(if b { "true" } else { "false" });
    }

    fn emit_open(&mut self, bracket: char) {
        self.out.push(bracket);
        self.depth += 1;
    }

    fn emit_line(&mut self) {
        if self.pretty {
            self.out.push('\n');
            for _ in 0..self.depth {
                self.out.push_str("  ");
            }
        }
    }

    /// Before entry `i` of an array or object.
    fn emit_entry(&mut self, i: usize) {
        if i > 0 {
            self.out.push(',');
        }
        self.emit_line();
    }

    fn emit_key(&mut self, i: usize, name: &str) {
        self.emit_entry(i);
        push_string(&mut self.out, name);
        self.out.push_str(if self.pretty { ": " } else { ":" });
    }

    fn emit_close(&mut self, bracket: char, entries: usize) {
        self.depth -= 1;
        if entries > 0 {
            self.emit_line();
        }
        self.out.push(bracket);
    }

    unsafe fn emit_value(&mut self, tv: *const TaggedVal) {
        if tv.is_null() {
            return self.emit_null();
        }
        let payload = (*tv).payload;
        match (*tv).tag {
            TAG_BOOL => self.emit_boolean(payload != 0),
            TAG_INT32 => self.emit_int(payload as i32),
            TAG_INT64 => self.emit_int(payload as i64),
            TAG_UINT64 => self.emit_int(payload),
            TAG_FLOAT64 => push_float(&mut self.out, f64::from_bits(payload)),
            TAG_FLOAT32 => push_float(&mut self.out, crate::string::f32_display_f64(f32::from_bits(payload as u32))),
            TAG_STR => push_string(&mut self.out, (*(payload as *const LinString)).as_str()),
            TAG_ARRAY => self.emit_array(payload as *const LinArray),
            TAG_MAP => self.emit_map(payload as *const LinMap),
            TAG_RECORD if payload != 0 => self.emit_record_at(payload as *const u8),
            TAG_SUMNODE => self.emit_sum_node(payload as *mut u8),
            _ => self.emit_null(),
        }
    }

    unsafe fn emit_elements(&mut self, len: usize, mut element: impl FnMut(&mut Self, usize)) {
        self.emit_open('[');
        for i in 0..len {
            self.emit_entry(i);
            element(self, i);
        }
        self.emit_close(']', len);
    }

    unsafe fn emit_array(&mut self, arr: *const LinArray) {
        let len = (*arr).len as usize;
        let data = (*arr).data;
        macro_rules! numbers {
            ($t:ty) => {
                self.emit_elements(len, |w, i| w.emit_int(*(data as *const $t).add(i)))
            };
        }
        match (*arr).elem_tag {
            0xFF => self.emit_elements(len, |w, i| w.emit_value(data.add(i) as *const TaggedVal)),
            SEALED_ARRAY_TAG => self.emit_elements(len, |w, i| {
                let payload = (data as *const u8).add(i * (*arr).elem_stride as usize);
                w.emit_record(payload.sub(SEALED_HEADER), (*arr).elem_named_desc)
            }),
            SEALED_PTR_ARRAY_TAG => self.emit_elements(len, |w, i| {
                let record = *(data as *const *const u8).add(i);
                if record.is_null() {
                    w.emit_null()
                } else {
                    w.emit_record_at(record)
                }
            }),
            TAG_INT8 => numbers!(i8),
            TAG_INT16 => numbers!(i16),
            TAG_INT32 => numbers!(i32),
            TAG_INT64 => numbers!(i64),
            TAG_UINT8 => numbers!(u8),
            TAG_UINT16 => numbers!(u16),
            TAG_UINT32 => numbers!(u32),
            TAG_UINT64 => numbers!(u64),
            TAG_FLOAT64 => self.emit_elements(len, |w, i| push_float(&mut w.out, *(data as *const f64).add(i))),
            TAG_FLOAT32 => self.emit_elements(len, |w, i| {
                push_float(&mut w.out, crate::string::f32_display_f64(*(data as *const f32).add(i)))
            }),
            _ => self.emit_elements(len, |w, i| {
                let elem = crate::array::lin_array_get_tagged(arr, i as i64);
                w.emit_value(elem);
                if !elem.is_null() {
                    lin_tagged_release(elem as *mut u8);
                }
            }),
        }
    }

    unsafe fn emit_map(&mut self, map: *const LinMap) {
        let mut entries = map_entries(map);
        entries.sort_unstable_by(|a, b| a.0.cmp(&b.0));
        self.emit_open('{');
        for (i, (key, value)) in entries.iter().enumerate() {
            self.emit_key(i, key);
            self.emit_value(value);
        }
        self.emit_close('}', entries.len());
    }

    /// A record with a header, which names its own descriptor.
    unsafe fn emit_record_at(&mut self, record: *const u8) {
        self.emit_record(record, *(record.add(16) as *const *const u8))
    }

    /// A record addressed as if it had a header.
    unsafe fn emit_record(&mut self, record: *const u8, named_desc: *const u8) {
        let fields = if named_desc.is_null() { Rc::from([]) } else { self.shapes.fields(named_desc) };
        self.emit_open('{');
        for (i, field) in fields.iter().enumerate() {
            self.emit_key(i, field.name);
            self.emit_slot(record, *field);
        }
        self.emit_close('}', fields.len());
    }

    unsafe fn emit_sum_node(&mut self, node: *mut u8) {
        let map = crate::sumnode::lin_sumnode_materialize(node) as *mut LinMap;
        if map.is_null() {
            return self.emit_null();
        }
        self.emit_map(map);
        crate::map::lin_map_release(map);
    }

    unsafe fn emit_slot(&mut self, record: *const u8, field: Field) {
        let slot = record.add(field.offset as usize);
        let pointer = || *(slot as *const *const u8);
        match NKind::from_u32(field.nkind) {
            Some(NKind::Int32) => self.emit_int(*(slot as *const i32)),
            Some(NKind::Int16) => self.emit_int(*(slot as *const i16)),
            Some(NKind::Int8) => self.emit_int(*(slot as *const i8)),
            Some(NKind::Int64) => self.emit_int(*(slot as *const i64)),
            Some(NKind::UInt32) => self.emit_int(*(slot as *const u32)),
            Some(NKind::UInt16) => self.emit_int(*(slot as *const u16)),
            Some(NKind::UInt8) => self.emit_int(*slot),
            Some(NKind::UInt64) => self.emit_int(*(slot as *const u64)),
            Some(NKind::Float64) => push_float(&mut self.out, *(slot as *const f64)),
            Some(NKind::Float32) => push_float(&mut self.out, crate::string::f32_display_f64(*(slot as *const f32))),
            Some(NKind::Bool) => self.emit_boolean(*slot != 0),
            Some(NKind::Str) => match (pointer() as *const LinString).as_ref() {
                Some(string) => push_string(&mut self.out, string.as_str()),
                None => self.emit_null(),
            },
            Some(NKind::Tagged) => self.emit_value(slot.cast()),
            Some(NKind::Array | NKind::Map | NKind::Sealed | NKind::SumNode) if pointer().is_null() => self.emit_null(),
            Some(NKind::Array) => self.emit_array(pointer().cast()),
            Some(NKind::Map) => self.emit_map(pointer().cast()),
            Some(NKind::Sealed) => self.emit_record_at(pointer()),
            Some(NKind::SumNode) => self.emit_sum_node(pointer().cast_mut()),
            None => self.emit_null(),
        }
    }
}

/// `value` as JSON text, indented when `pretty`.
pub(crate) unsafe fn to_bytes(value: *const u8, pretty: bool) -> Vec<u8> {
    let mut writer = Writer { out: String::with_capacity(128), pretty, depth: 0, shapes: Shapes::default() };
    writer.emit_value(value as *const TaggedVal);
    writer.out.into_bytes()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn strings_and_floats_are_written_as_serde_writes_them() {
        let mut seed = 0x2545_F491_4F6C_DD1Du64;
        let mut next = move || {
            seed ^= seed << 13;
            seed ^= seed >> 7;
            seed ^= seed << 17;
            seed
        };
        let alphabet: Vec<char> = (0u8..0x80).map(char::from).chain(['é', '\u{2028}', '\u{fffd}', '😀']).collect();
        for round in 0..20_000 {
            let len = round % 50;
            let special = next() % 4 == 0;
            let text: String = (0..len)
                .map(|_| {
                    if special || next() % 16 == 0 {
                        alphabet[next() as usize % alphabet.len()]
                    } else {
                        'a'
                    }
                })
                .collect();
            let mut out = String::new();
            push_string(&mut out, &text);
            assert_eq!(out, serde_json::to_string(&text).unwrap(), "{text:?}");
        }
        for f in [0.0, -0.0, 1.0, f64::NAN, f64::INFINITY, f64::NEG_INFINITY, f64::MAX, f64::MIN_POSITIVE, 5e-324, 1e21, 1e-7]
            .into_iter()
            .chain((0..5000).map(|_| f64::from_bits(next())))
        {
            let mut out = String::new();
            push_float(&mut out, f);
            assert_eq!(out, serde_json::to_string(&f).unwrap());
        }
    }
}
