use crate::string::{LinString, lin_string_from_bytes};
use crate::array::LinArray;
use crate::tagged::{
    alloc_tagged, TaggedVal, TAG_ARRAY, TAG_BOOL, TAG_FLOAT32, TAG_FLOAT64, TAG_INT32, TAG_INT64, TAG_MAP, TAG_NULL,
    TAG_RECORD, TAG_STR, TAG_SUMNODE, TAG_UINT64,
};
use minijinja::value::{Enumerator, Object, ObjectExt};
use minijinja::Value;
use std::collections::{BTreeMap, HashMap};
use std::sync::Arc;
use crate::fs::{make_error_tagged, resolve_lin_str};

/// Whether `data` is a box rather than a bare `LinMap`. A box's first word is its tag alone; a
/// map's holds its reference count and length, so only an empty map with as many references as a
/// tag reads alike. Its second word holds a capacity (0 or a power of two) below a key kind (at
/// most `KEY_KIND_NARROW`), a form no payload pointer has; the box of null is the one with a null
/// payload.
unsafe fn is_boxed_data(data: *const u8) -> bool {
    let words = data as *const u64;
    let head = words.read_unaligned();
    if ![TAG_MAP, TAG_STR, TAG_ARRAY, TAG_NULL, TAG_RECORD].iter().any(|&tag| head == u64::from(tag)) {
        return false;
    }
    let second = words.add(1).read_unaligned();
    let (capacity, key_kind) = (second as u32, second >> 32);
    let of_a_map = key_kind <= u64::from(crate::map::KEY_KIND_NARROW) && (capacity == 0 || capacity.is_power_of_two());
    head == u64::from(TAG_NULL) || !of_a_map
}

/// Bridge a Lin data value to a `serde_json::Value` for use as a minijinja render
/// context. `tagged_to_json` expects a `TaggedVal*`; the foreign `{}` arg may instead
/// arrive as a bare `LinMap*` (the param does not force boxing in every code path),
/// so detect the tag and synthesise a stack `TaggedVal(TAG_MAP)` for a raw map
/// pointer. `tagged_to_json` only reads tag+payload — it neither frees nor takes
/// ownership, so the synthesised stack value is safe.
unsafe fn data_to_context(data: *const u8) -> Value {
    let mut shapes = Shapes::default();
    if data.is_null() {
        return Value::from_object(BTreeMap::<Value, Value>::new());
    }
    if is_boxed_data(data) {
        context_value(data as *const TaggedVal, &mut shapes)
    } else {
        let tv = TaggedVal { tag: TAG_MAP, _pad: [0; 7], payload: data as u64 };
        context_value(&tv, &mut shapes)
    }
}

/// The field names of one record layout, shared by every record of it in a context.
struct Shape {
    /// In the order a map enumerates them.
    names: Box<[Value]>,
    /// Where each field, in layout order, goes in that order.
    places: Box<[usize]>,
}

/// The layouts met while building one context, by their descriptor.
type Shapes = HashMap<usize, Arc<Shape>>;

/// A record as a template sees it: a map of its fields, held without a tree of its own.
struct Record {
    shape: Arc<Shape>,
    values: Box<[Value]>,
}

impl std::fmt::Debug for Record {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_map().entries(self.shape.names.iter().zip(self.values.iter())).finish()
    }
}

impl Object for Record {
    fn get_value(self: &Arc<Self>, key: &Value) -> Option<Value> {
        let at = self.shape.names.binary_search(key).ok()?;
        Some(self.values[at].clone())
    }

    fn get_value_by_str(self: &Arc<Self>, key: &str) -> Option<Value> {
        let at = self.shape.names.binary_search_by(|name| name.as_str().unwrap_or_default().cmp(key)).ok()?;
        Some(self.values[at].clone())
    }

    fn enumerate(self: &Arc<Self>) -> Enumerator {
        self.mapped_rev_enumerator(|record| Box::new(record.shape.names.iter().cloned()))
    }
}

/// The shape of the records `named_desc` describes.
unsafe fn shape_of(named_desc: *const u8, shapes: &mut Shapes) -> Arc<Shape> {
    let shape = shapes.entry(named_desc as usize).or_insert_with(|| {
        let mut fields = Vec::new();
        crate::sealed::record_walk_fields(named_desc, |name, _, _, _| {
            fields.push((Value::from(std::str::from_utf8_unchecked(name)), fields.len()));
        });
        fields.sort_by(|a, b| a.0.cmp(&b.0));
        let mut places = vec![0; fields.len()].into_boxed_slice();
        for (place, (_, field)) in fields.iter().enumerate() {
            places[*field] = place;
        }
        Arc::new(Shape { names: fields.into_iter().map(|(name, _)| name).collect(), places })
    });
    shape.clone()
}

/// The value a template sees for a Lin value: the same as its `toJson` form, built directly.
unsafe fn context_value(tv: *const TaggedVal, shapes: &mut Shapes) -> Value {
    if tv.is_null() {
        return Value::from(());
    }
    if matches!((*tv).tag, TAG_ARRAY | TAG_MAP | TAG_RECORD | TAG_SUMNODE) {
        return crate::deep::walk_into((*tv).payload as usize, crate::deep::JSON, || compound_value(tv, shapes));
    }
    compound_value(tv, shapes)
}

unsafe fn compound_value(tv: *const TaggedVal, shapes: &mut Shapes) -> Value {
    let payload = (*tv).payload;
    let integer = |v: i64| if v < 0 { Value::from(v) } else { Value::from(v as u64) };
    let number = |v: f64| if v.is_finite() { Value::from(v) } else { Value::from(()) };
    match (*tv).tag {
        TAG_BOOL => Value::from(payload != 0),
        TAG_INT32 => integer(i64::from(payload as i32)),
        TAG_INT64 => integer(payload as i64),
        TAG_UINT64 => Value::from(payload),
        TAG_FLOAT64 => number(f64::from_bits(payload)),
        TAG_FLOAT32 => number(crate::string::f32_display_f64(f32::from_bits(payload as u32))),
        TAG_STR => Value::from((*(payload as *const LinString)).as_str()),
        TAG_ARRAY => {
            let arr = payload as *const LinArray;
            let mut items = Vec::with_capacity((*arr).len as usize);
            for i in 0..(*arr).len as i64 {
                let elem = crate::array::lin_array_get_tagged(arr, i);
                items.push(context_value(elem as *const TaggedVal, shapes));
                if !elem.is_null() {
                    crate::tagged::lin_tagged_release(elem as *mut u8);
                }
            }
            Value::from(items)
        }
        TAG_MAP => Value::from_object(
            crate::json_serialize::map_entries(payload as *const crate::map::LinMap)
                .into_iter()
                .map(|(key, val)| (Value::from(&*key), context_value(&val, shapes)))
                .collect::<BTreeMap<_, _>>(),
        ),
        TAG_RECORD => {
            let record = payload as *const u8;
            if record.is_null() {
                return Value::from(());
            }
            let named_desc = *((record.add(16)) as *const *const u8);
            let shape = shape_of(named_desc, shapes);
            let mut values = vec![Value::UNDEFINED; shape.names.len()].into_boxed_slice();
            let mut field = 0;
            crate::sealed::record_walk_fields(named_desc, |_, offset, kind, nested| {
                let boxed = crate::sealed::box_field_value(record, offset, kind, nested);
                values[shape.places[field]] = context_value(boxed as *const TaggedVal, shapes);
                field += 1;
                if !boxed.is_null() {
                    crate::tagged::lin_tagged_release(boxed);
                }
            });
            Value::from_object(Record { shape, values })
        }
        TAG_SUMNODE => {
            let map = crate::map::dynamic_to_map(tv);
            let value = context_value(&TaggedVal { tag: TAG_MAP, _pad: [0; 7], payload: map as u64 }, shapes);
            crate::map::lin_map_release(map);
            value
        }
        _ => Value::from(()),
    }
}

unsafe fn ok_string(out: &str) -> *mut u8 {
    let ls = lin_string_from_bytes(out.as_ptr(), out.len() as u32);
    alloc_tagged(TAG_STR, ls as u64)
}

/// Render a Jinja-style template **string** against a data object.
///
/// Templating is delegated to the `minijinja` crate (ADR-037). Syntax is Jinja:
/// `{{ var }}` substitutions, `{% for %}` / `{% if %}` control flow, and the
/// standard filter set. Undefined / missing variables render as the empty string
/// (minijinja's default `Undefined` behaviour — strict mode is NOT enabled).
///
/// This entry point takes the template as an in-memory string and registers a single
/// anonymous template (compiled once per thread, see [`compiled`]), so `{% extends %}` / `{% include %}` have nothing to resolve
/// against. For layout/inheritance, use `lin_template_render_path` (ADR-037), which
/// loads from a directory.
///
/// Signature (C-ABI): `(template: *const LinString, data: *const u8) -> *mut u8`
/// where the result is a Lin tagged value (`AnyVal`): a `TAG_STR` wrapping the
/// rendered string on success, or an `Error` object `{type:error,message}` on a
/// render/parse failure (faithful to Lin's `is Error` convention — see ADR-037).
///
/// `data` may be a raw `LinMap*` or a `TaggedVal*(TAG_MAP)`; both are
/// accepted and bridged to a `serde_json::Value::Object` via `tagged_to_json`.
#[no_mangle]
pub unsafe extern "C-unwind" fn lin_template_render(
    template: *const LinString,
    data: *const u8,
) -> *mut u8 {
    let src = (*template).as_str();
    let ctx = data_to_context(data);

    let env = match compiled(src) {
        Ok(env) => env,
        Err(e) => return make_error_tagged(&format!("template syntax error: {}", e)),
    };
    let tmpl = match env.get_template("template") {
        Ok(t) => t,
        Err(e) => return make_error_tagged(&format!("template error: {}", e)),
    };
    match tmpl.render(&ctx) {
        Ok(out) => ok_string(&out),
        Err(e) => make_error_tagged(&format!("template render error: {}", e)),
    }
}

/// Templates compiled on this thread, most recently used first: compiling costs as much as rendering,
/// and a template string is usually rendered many times.
const COMPILED_KEPT: usize = 16;
/// Longer sources are compiled every time, so the cache stays small.
const COMPILED_LIMIT: usize = 64 * 1024;

type Compiled = std::rc::Rc<minijinja::Environment<'static>>;

thread_local! {
    static COMPILED: std::cell::RefCell<Vec<(String, Compiled)>> = const { std::cell::RefCell::new(Vec::new()) };
}

/// An environment holding `src` as its one template, `"template"`.
fn compiled(src: &str) -> Result<Compiled, minijinja::Error> {
    let kept = COMPILED.with_borrow_mut(|kept| {
        let at = kept.iter().position(|(s, _)| s == src)?;
        kept[..=at].rotate_right(1);
        Some(kept[0].1.clone())
    });
    if let Some(env) = kept {
        return Ok(env);
    }
    // Render with a fresh environment. Undefined variables stay empty (default).
    let mut env = minijinja::Environment::new();
    env.add_template_owned("template", src.to_string())?;
    let env = Compiled::new(env);
    if src.len() <= COMPILED_LIMIT {
        COMPILED.with_borrow_mut(|kept| {
            kept.truncate(COMPILED_KEPT - 1);
            kept.insert(0, (src.to_string(), env.clone()));
        });
    }
    Ok(env)
}

/// Render a Jinja-style template **file** against a data object, with full layout
/// support (ADR-037).
///
/// Unlike `lin_template_render`, this resolves the template through minijinja's
/// `path_loader` rooted at the template file's own directory. That makes template
/// inheritance work: a page template can `{% extends "base.jinja" %}` and fill
/// `{% block %}`s, or pull in partials with `{% include "_nav.jinja" %}`, and the
/// referenced files are loaded by name from the same directory.
///
/// The loaded template name is the file's basename (e.g. `page.jinja`); referenced
/// templates use their basename too (they live alongside it). Loading is lazy — only
/// templates actually referenced are read from disk.
///
/// Signature (C-ABI): `(path: *const u8, data: *const u8) -> *mut u8`. `path` may be a
/// bare `LinString*` or a `TaggedVal*(Str)`. Result is the same `AnyVal` convention as
/// `lin_template_render`: `TAG_STR` on success, `{type:error,message}` on a missing
/// file or a syntax/render error.
#[no_mangle]
pub unsafe extern "C-unwind" fn lin_template_render_path(
    path: *const u8,
    data: *const u8,
) -> *mut u8 {
    let path_str = match resolve_lin_str(path) {
        Some(s) => s,
        None => return make_error_tagged("invalid UTF-8 template path"),
    };

    // Split into the loader root (directory) and the template name (basename). The
    // path_loader resolves `{% extends %}`/`{% include %}` names against this root, so
    // base layouts and partials are found next to the entry template.
    let (dir, name) = match path_str.rfind('/') {
        Some(i) => (&path_str[..i], &path_str[i + 1..]),
        None => (".", path_str.as_str()),
    };

    let ctx = data_to_context(data);

    let mut env = minijinja::Environment::new();
    env.set_loader(minijinja::path_loader(dir));
    let tmpl = match env.get_template(name) {
        Ok(t) => t,
        // A get_template error here is either "template not found" (missing file) or a
        // syntax error in the entry/parent template; both map onto the Error convention.
        Err(e) => return make_error_tagged(&format!("template error: {}", e)),
    };
    match tmpl.render(&ctx) {
        Ok(out) => ok_string(&out),
        Err(e) => make_error_tagged(&format!("template render error: {}", e)),
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn an_empty_map_is_not_a_box_whatever_its_capacity_and_key_kind() {
        let boxed = |head: u8, second: u64| {
            let words = [u64::from(head), second];
            unsafe { super::is_boxed_data(words.as_ptr() as *const u8) }
        };
        for tag in [super::TAG_MAP, super::TAG_STR, super::TAG_ARRAY, super::TAG_RECORD] {
            for capacity in [0u64, 1, 8, 1 << 16, 1 << 20] {
                for key_kind in 0..=u64::from(crate::map::KEY_KIND_NARROW) {
                    assert!(!boxed(tag, capacity | key_kind << 32), "{tag} {capacity} {key_kind}");
                }
            }
            let payload = Box::new(0u64);
            assert!(boxed(tag, &*payload as *const u64 as u64));
        }
        assert!(boxed(super::TAG_NULL, 0));
    }

    use super::*;

    #[test]
    fn the_context_is_what_the_json_form_would_give() {
        let text = r#"{"z":1,"a":-2,"big":18446744073709551615,"f":1.5,"w":2.0,"s":"é","t":true,"n":null,
            "list":[1,[],{},{"k":"v","a":[2.5]}],"nested":{"b":{"c":[{"d":1},{"d":2}]}}}"#;
        unsafe {
            let parsed: serde_json::Value = serde_json::from_str(text).unwrap();
            let tagged = crate::json::json_to_tagged(&parsed);
            let direct = data_to_context(tagged);
            let through_json = Value::from_serialize(crate::json::tagged_to_json(tagged));
            assert_eq!(direct, through_json);
            assert_eq!(format!("{direct:?}"), format!("{through_json:?}"));
            crate::tagged::lin_tagged_release(tagged);
        }
    }
}
