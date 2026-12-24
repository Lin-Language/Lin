//! `std/regex` runtime support: bind the Rust `regex` crate (RE2-style, linear time, no
//! backtracking, no ReDoS) behind a thin set of `lin_regex_*` intrinsics.
//!
//! ## Handle model
//! A compiled pattern is an opaque `TAG_HANDLE` runtime handle (`LinRegex`, handle kind
//! `HANDLE_KIND_REGEX`), atomically refcounted like a thread pool or worker handle: the generic
//! tag-aware retain/release (`async_rt::handle_retain` / `handle_release`) keeps it alive while any
//! value refers to it, and the last release frees the compiled `regex::Regex` (#518; it used to be
//! `Box::leak`ed, so a pattern compiled per request grew without bound). `regex::Regex` is `Sync`,
//! so a handle crosses worker boundaries by sharing (an atomic +1, `transfer.rs`'s `TAG_HANDLE` arm).
//! `compile` returns the canonical `{type:error,message}` value for an invalid pattern.
//!
//! ## Offsets
//! All offsets exposed to Lin are **codepoint** offsets (Lin strings are codepoint-aware).
//! The `regex` crate works in UTF-8 byte offsets internally; we translate byte→codepoint on
//! the way out. For pure-ASCII text the two coincide and the translation is effectively free.

use std::borrow::Cow;
use std::ops::Range;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, OnceLock};
use crate::array::{lin_array_alloc, lin_array_push_tagged};
use crate::fs::{borrow_lin_str, make_error_tagged, make_string, resolve_lin_str};
use crate::map::{lin_map_alloc, map_store};
use crate::string::{lin_string_release, LinString};
use crate::tagged::retain_tagged_payload;
use crate::tagged::{alloc_tagged, TaggedVal, TAG_ARRAY, TAG_INT32, TAG_MAP, TAG_NULL, TAG_STR};

use regex::{Regex, RegexBuilder};

type AsciiRegex = regex::bytes::Regex;

/// Bytes of ASCII text a pattern has searched in its Unicode form before a further search builds
/// the ASCII form, so that a pattern used once, or on little text, is compiled once.
const ASCII_AFTER_BYTES: usize = 8 << 10;
/// Limits of the ASCII form. A pattern that does not fit keeps only its Unicode form.
const ASCII_SIZE: usize = 64 << 10;
const ASCII_CACHE_BYTES: usize = 96 << 10;
/// The longest subject of unknown encoding that is checked for ASCII on each single search.
const ASCII_CHECK_LEN: usize = 256;

/// A compiled pattern. On ASCII text `\d`, `\w`, `\s`, `\b`, `.`, negated classes and
/// case-insensitive letters match the same with Unicode off, in far smaller programs, so a pattern
/// that is searched enough also gets that form.
struct Pattern {
    unicode: Regex,
    source: String,
    /// `Some(None)` from the start for a pattern that has no ASCII form.
    ascii: OnceLock<Option<AsciiRegex>>,
    searched: AtomicUsize,
}

/// Whether `pattern` can mean the same with Unicode off on ASCII text. A non-ASCII character can
/// match an ASCII one under case folding (the Kelvin sign matches `k`), so none may be written,
/// literally or as an escape.
fn may_have_ascii_form(pattern: &str) -> bool {
    pattern.is_ascii() && !["\\p", "\\P", "\\x", "\\u", "\\U"].iter().any(|e| pattern.contains(e))
}

fn ascii_form(pattern: &str) -> Option<AsciiRegex> {
    regex::bytes::RegexBuilder::new(pattern)
        .unicode(false)
        .size_limit(ASCII_SIZE)
        .dfa_size_limit(ASCII_CACHE_BYTES)
        .build()
        .ok()
}

impl Pattern {
    fn new(unicode: Regex, source: &str) -> Self {
        let ascii = OnceLock::new();
        if !may_have_ascii_form(source) {
            let _ = ascii.set(None);
        }
        Pattern { unicode, source: source.to_owned(), ascii, searched: AtomicUsize::new(0) }
    }

    /// The ASCII form, for a search of `len` bytes of ASCII text.
    fn ascii_for(&self, len: usize) -> Option<&AsciiRegex> {
        if let Some(built) = self.ascii.get() {
            return built.as_ref();
        }
        if self.searched.fetch_add(len, Ordering::Relaxed) < ASCII_AFTER_BYTES {
            return None;
        }
        self.ascii.get_or_init(|| ascii_form(&self.source)).as_ref()
    }

    /// The form to search `text` with. `whole` says the operation reads all of `text`.
    unsafe fn form(&self, s: *const u8, text: &str, whole: bool) -> Form<'_> {
        if matches!(self.ascii.get(), Some(None)) || !is_ascii_subject(s, text, whole) {
            return Form::Unicode(&self.unicode);
        }
        match self.ascii_for(text.len()) {
            Some(re) => Form::Ascii(re),
            None => Form::Unicode(&self.unicode),
        }
    }
}

/// Whether `text`, the text of `s`, is ASCII, where that costs little beside the operation.
unsafe fn is_ascii_subject(s: *const u8, text: &str, whole: bool) -> bool {
    if !s.is_null() && (s as *const u64).read_unaligned() != crate::tagged::TAG_STR as u64 {
        let string = s as *const LinString;
        let known = if whole {
            LinString::is_ascii_cached(string, false)
        } else {
            LinString::ascii_known(string, text.len())
        };
        if let Some(ascii) = known {
            return ascii;
        }
    }
    (whole || text.len() <= ASCII_CHECK_LEN) && text.is_ascii()
}

/// The form of a pattern chosen for one subject. The `Ascii` form is only given ASCII text, so
/// every slice it reports is UTF-8.
#[derive(Clone, Copy)]
enum Form<'r> {
    Unicode(&'r Regex),
    Ascii(&'r AsciiRegex),
}

enum Found<'h> {
    Unicode(regex::Captures<'h>),
    Ascii(regex::bytes::Captures<'h>),
}

impl Found<'_> {
    fn get(&self, i: usize) -> Option<Range<usize>> {
        match self {
            Found::Unicode(c) => c.get(i).map(|m| m.range()),
            Found::Ascii(c) => c.get(i).map(|m| m.range()),
        }
    }

    fn name(&self, name: &str) -> Option<Range<usize>> {
        match self {
            Found::Unicode(c) => c.name(name).map(|m| m.range()),
            Found::Ascii(c) => c.name(name).map(|m| m.range()),
        }
    }
}

impl<'r> Form<'r> {
    fn is_match(self, text: &str) -> bool {
        match self {
            Form::Unicode(re) => re.is_match(text),
            Form::Ascii(re) => re.is_match(text.as_bytes()),
        }
    }

    fn captures<'h>(self, text: &'h str) -> Option<Found<'h>> {
        match self {
            Form::Unicode(re) => re.captures(text).map(Found::Unicode),
            Form::Ascii(re) => re.captures(text.as_bytes()).map(Found::Ascii),
        }
    }

    fn for_each_captures<'h>(self, text: &'h str, f: impl FnMut(Found<'h>)) {
        match self {
            Form::Unicode(re) => re.captures_iter(text).map(Found::Unicode).for_each(f),
            Form::Ascii(re) => re.captures_iter(text.as_bytes()).map(Found::Ascii).for_each(f),
        }
    }

    fn replace<'h>(self, text: &'h str, replacement: &str, all: bool) -> Cow<'h, str> {
        match self {
            Form::Unicode(re) if all => re.replace_all(text, replacement),
            Form::Unicode(re) => re.replace(text, replacement),
            Form::Ascii(re) => {
                let out = if all {
                    re.replace_all(text.as_bytes(), replacement.as_bytes())
                } else {
                    re.replace(text.as_bytes(), replacement.as_bytes())
                };
                // Pieces of ASCII text and of `replacement`, which is cut only at ASCII bytes.
                match out {
                    Cow::Borrowed(_) => Cow::Borrowed(text),
                    Cow::Owned(bytes) => Cow::Owned(unsafe { String::from_utf8_unchecked(bytes) }),
                }
            }
        }
    }

    fn split<'h>(self, text: &'h str, mut f: impl FnMut(&'h str)) {
        match self {
            Form::Unicode(re) => re.split(text).for_each(f),
            Form::Ascii(re) => re
                .split(text.as_bytes())
                .for_each(|piece| f(unsafe { std::str::from_utf8_unchecked(piece) })),
        }
    }
}

/// A compiled pattern behind a `TAG_HANDLE` box. The first two words are the handle header every
/// `TAG_HANDLE` payload shares (`{ kind, rc }`, see `async_rt::handle_retain`).
#[repr(C)]
pub(crate) struct LinRegex {
    kind: u32,
    rc: std::sync::atomic::AtomicU32,
    re: Arc<Pattern>,
}

/// Take one more reference on a `LinRegex` handle.
pub(crate) unsafe fn regex_retain(h: *const LinRegex) {
    (*h).rc.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
}

/// Drop one reference on a `LinRegex` handle; the last one frees the compiled pattern.
pub(crate) unsafe fn regex_release(h: *mut LinRegex) {
    if (*h).rc.fetch_sub(1, std::sync::atomic::Ordering::Release) != 1 {
        return;
    }
    std::sync::atomic::fence(std::sync::atomic::Ordering::Acquire);
    drop(Box::from_raw(h));
}

/// Borrow the `Regex` behind a boxed `Regex` argument (`TaggedVal*(TAG_HANDLE)` of kind
/// `HANDLE_KIND_REGEX`). The caller holds a reference for the duration of the call. Returns `None`
/// for a null pointer or any other value, so callers degenerate gracefully.
unsafe fn handle_to_regex<'a>(handle: *const u8) -> Option<&'a Pattern> {
    if handle.is_null() {
        return None;
    }
    let tv = &*(handle as *const TaggedVal);
    if tv.tag != crate::tagged::TAG_HANDLE || tv.payload == 0 {
        return None;
    }
    let h = tv.payload as *const LinRegex;
    if (*h).kind != crate::async_rt::HANDLE_KIND_REGEX {
        return None;
    }
    Some(&(*h).re)
}

/// A cursor over `subject`, the borrowed text of `s`.
unsafe fn cp_cursor(s: *const u8) -> CpCursor {
    let raw = !s.is_null() && (s as *const u64).read_unaligned() != crate::tagged::TAG_STR as u64;
    let ascii = raw && LinString::is_ascii_cached(s as *const LinString, false) == Some(true);
    CpCursor { ascii, ..CpCursor::default() }
}

/// The subject or replacement of a regex call, borrowed from the caller's string. A string already
/// known to be ASCII is not validated again, so a call costs the search rather than the length.
unsafe fn subject<'a>(s: *const u8) -> Option<&'a str> {
    if !s.is_null() && (s as *const u64).read_unaligned() != crate::tagged::TAG_STR as u64 {
        let string = s as *const LinString;
        if LinString::ascii_known(string, (*string).len as usize) == Some(true) {
            return Some((*string).as_str());
        }
    }
    borrow_lin_str(s)
}

/// Build a tagged `String` value (`TaggedVal*(Str)`) owning a fresh `LinString`.
unsafe fn tagged_str(s: &str) -> TaggedVal {
    let mut tv: TaggedVal = std::mem::zeroed();
    tv.tag = TAG_STR;
    tv.payload = make_string(s) as u64;
    tv
}

/// Maps byte offsets within one string to codepoint offsets. Offsets must not decrease, so that
/// converting every match of a string reads it once.
#[derive(Default)]
struct CpCursor {
    byte: usize,
    cp: usize,
    /// The subject is known to be ASCII, so a byte offset is a codepoint offset.
    ascii: bool,
}

impl CpCursor {
    fn to_cp(&mut self, s: &str, byte_off: usize) -> i32 {
        if self.ascii {
            return byte_off as i32;
        }
        self.cp += s[self.byte..byte_off].chars().count();
        self.byte = byte_off;
        self.cp as i32
    }
}

type MatchFields = [(&'static str, TaggedVal); 5];

/// The fields of a `Match` from a `regex::Captures`, for `sealed::record_from_fields` (PERFORMANCE.md § Runtime-built records):
///   { text:String, start:Int32, end:Int32, groups:(String|Null)[], named:{ String: String } }
/// `groups[0]` is the whole match; a non-participating positional group is a genuine `Null`
/// hole. `named` is a LinMap carrying only the named groups that matched, so an absent named group
/// reads back as `Null` via ordinary map indexing. Each value holds one +1 payload reference.
unsafe fn match_fields(s: &str, re: &Regex, caps: &Found, cursor: &mut CpCursor) -> MatchFields {
    let whole = caps.get(0).expect("captures always have group 0");
    let int32 = |v: i32| TaggedVal { tag: TAG_INT32, _pad: [0; 7], payload: v as i64 as u64 };

    // The whole match is both `text` and `groups[0]`: one string, two references.
    let text = tagged_str(&s[whole.clone()]);

    // groups: (String | Null)[], one entry per capture group (index 0 = whole match).
    let ngroups = re.captures_len();
    let groups = lin_array_alloc(ngroups.max(1) as u64);
    for i in 0..ngroups {
        // lin_array_push_tagged TRANSFERS ownership of the inner heap value into the array slot
        // (no retain): do NOT release the fresh LinString afterwards.
        let tv = match caps.get(i) {
            Some(_) if i == 0 => {
                retain_tagged_payload(&text);
                text
            }
            Some(g) => tagged_str(&s[g]),
            None => TaggedVal { tag: TAG_NULL, _pad: [0; 7], payload: 0 },
        };
        lin_array_push_tagged(groups, &tv as *const TaggedVal as *const u8);
    }

    // named: only the groups that participated.
    let named = lin_map_alloc(4, 0);
    for name in re.capture_names().flatten() {
        if let Some(g) = caps.name(name) {
            let k = make_string(name);
            let tv = tagged_str(&s[g]);
            map_store(named, k, &tv);
            lin_string_release(k);
            lin_string_release(tv.payload as *mut LinString);
        }
    }

    [
        ("text", text),
        // codepoint offsets
        ("start", int32(cursor.to_cp(s, whole.start))),
        ("end", int32(cursor.to_cp(s, whole.end))),
        ("groups", TaggedVal { tag: TAG_ARRAY, _pad: [0; 7], payload: groups as u64 }),
        ("named", TaggedVal { tag: TAG_MAP, _pad: [0; 7], payload: named as u64 }),
    ]
}

/// Compiled-size limits a kept pattern is built under, smallest first. A pattern is charged the
/// first it fits, as the crate does not report a compiled size.
const PATTERN_SIZES: [usize; 3] = [64 << 10, 1 << 20, 4 << 20];
/// The most one match cache of a kept pattern may grow to.
const MATCH_CACHE_BYTES: usize = 512 << 10;

thread_local! {
    /// `None` for a pattern too large to keep.
    static COMPILED: crate::compiled_cache::Cache<Option<Arc<Pattern>>> = const { crate::compiled_cache::Cache::new() };
}

fn compiled(pattern: &str) -> Result<Arc<Pattern>, regex::Error> {
    let kept = COMPILED.with(|cache| {
        cache.get(pattern, || {
            for size in PATTERN_SIZES {
                let built = RegexBuilder::new(pattern)
                    .size_limit(size)
                    .dfa_size_limit(MATCH_CACHE_BYTES)
                    .build();
                match built {
                    // A forward and a reverse program, each with its match cache, in both forms.
                    Ok(re) => {
                        let charge = 2 * (size + MATCH_CACHE_BYTES + ASCII_SIZE + ASCII_CACHE_BYTES);
                        return Ok((Some(Arc::new(Pattern::new(re, pattern))), charge));
                    }
                    Err(regex::Error::CompiledTooBig(_)) => {}
                    Err(e) => return Err(e),
                }
            }
            Ok((None, 0))
        })
    })?;
    match kept {
        Some(re) => Ok(re),
        None => Regex::new(pattern).map(|re| Arc::new(Pattern::new(re, pattern))),
    }
}

/// Compile a pattern. Declared `=> Regex | Error`: on success returns a fresh `TAG_HANDLE` box
/// owning the only reference to a new `LinRegex`; on an invalid pattern, the canonical
/// `{type:error,message}` value.
#[no_mangle]
pub unsafe extern "C" fn lin_regex_compile(pattern: *const u8) -> *mut u8 {
    let pat = match resolve_lin_str(pattern) {
        Some(s) => s,
        None => return make_error_tagged("regex: invalid pattern string"),
    };
    match compiled(&pat) {
        Ok(re) => {
            let h = Box::into_raw(Box::new(LinRegex {
                kind: crate::async_rt::HANDLE_KIND_REGEX,
                rc: std::sync::atomic::AtomicU32::new(1),
                re,
            }));
            alloc_tagged(crate::tagged::TAG_HANDLE, h as u64)
        }
        Err(e) => make_error_tagged(&format!("regex: {e}")),
    }
}

/// True if `re` matches anywhere in `s`. Returns a `u8` boolean.
#[no_mangle]
pub unsafe extern "C" fn lin_regex_is_match(handle: *const u8, s: *const u8) -> u8 {
    let re = match handle_to_regex(handle) {
        Some(r) => r,
        None => return 0,
    };
    let hay = match subject(s) {
        Some(s) => s,
        None => return 0,
    };
    re.form(s, hay, false).is_match(hay) as u8
}

/// The first (leftmost) match of `handle` in `s` as `Match` fields, or `None`.
unsafe fn find_fields(handle: *const u8, s: *const u8) -> Option<MatchFields> {
    let re = handle_to_regex(handle)?;
    let hay = subject(s)?;
    let caps = re.form(s, hay, false).captures(hay)?;
    Some(match_fields(hay, &re.unicode, &caps, &mut cp_cursor(s)))
}

/// Every non-overlapping match, left to right, as `Match` fields.
unsafe fn find_all_fields(handle: *const u8, s: *const u8) -> Vec<MatchFields> {
    let (Some(re), Some(hay)) = (handle_to_regex(handle), subject(s)) else {
        return Vec::new();
    };
    let mut cursor = cp_cursor(s);
    let mut all = Vec::new();
    re.form(s, hay, true).for_each_captures(hay, |caps| all.push(match_fields(hay, &re.unicode, &caps, &mut cursor)));
    all
}

/// First (leftmost) match, or null. Declared `=> Match | Null`, so (PERFORMANCE.md § Runtime-built records) the call passes
/// `Match`'s descriptors and the result is the raw sealed `Match` struct (the `Match | Null`
/// nullable-record representation).
#[no_mangle]
pub unsafe extern "C-unwind" fn lin_regex_find(
    handle: *const u8,
    s: *const u8,
    named_desc: *const u8,
    heap_desc: *const u8,
) -> *mut u8 {
    match find_fields(handle, s) {
        Some(fields) => crate::sealed::record_from_fields(&fields, named_desc, heap_desc),
        None => std::ptr::null_mut(),
    }
}

/// All non-overlapping matches left-to-right (empty if none). Declared `=> Match[]`, so (PERFORMANCE.md § Runtime-built records)
/// the result is a raw pointer-backed sealed array of `Match` structs.
#[no_mangle]
pub unsafe extern "C-unwind" fn lin_regex_find_all(
    handle: *const u8,
    s: *const u8,
    named_desc: *const u8,
    heap_desc: *const u8,
) -> *mut u8 {
    let all = find_all_fields(handle, s);
    crate::sealed::record_array_from_fields(all.into_iter(), named_desc, heap_desc) as *mut u8
}

/// Replace the first match (`all == 0`) or every match (`all != 0`) of `re` in `s` with
/// `replacement`, applying `$1`/`${name}`/`$$` substitution (the `regex` crate's native
/// `Replacer` syntax). Returns a bare `LinString*` (the `=> String` foreign ABI contract).
#[no_mangle]
pub unsafe extern "C" fn lin_regex_replace(
    handle: *const u8,
    s: *const u8,
    replacement: *const u8,
    all: u8,
) -> *mut LinString {
    let hay = subject(s).unwrap_or_default();
    let rep = subject(replacement).unwrap_or_default();
    let re = match handle_to_regex(handle) {
        Some(r) => r,
        None => return make_string(hay),
    };
    let out = re.form(s, hay, all != 0).replace(hay, rep, all != 0);
    make_string(&out)
}

/// Split `s` around every non-overlapping match of `re`. Returns a `String[]`; if the pattern
/// never matches the result is the single-element array `[s]`.
#[no_mangle]
pub unsafe extern "C-unwind" fn lin_regex_split(handle: *const u8, s: *const u8) -> *mut u8 {
    let hay = subject(s).unwrap_or_default();
    let arr = lin_array_alloc(8);
    let re = match handle_to_regex(handle) {
        Some(r) => r,
        None => {
            // lin_array_push_tagged TRANSFERS the fresh LinString into the slot — no release.
            let tv = tagged_str(&hay);
            lin_array_push_tagged(arr, &tv as *const TaggedVal as *const u8);
            return arr as *mut u8;
        }
    };
    re.form(s, hay, true).split(hay, |piece| {
        let tv = tagged_str(piece);
        lin_array_push_tagged(arr, &tv as *const TaggedVal as *const u8);
    });
    // A raw `String[]` (`LinArray*` of TAG_STR elements, like `lin_string_split`): the stdlib
    // declares `=> String[]`, so codegen expects the bare array pointer, not a boxed TaggedVal.
    arr as *mut u8
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::string::lin_string_from_bytes;
    use crate::tagged::{lin_tagged_release, TAG_INT32};

    unsafe fn lin_str(s: &str) -> *mut u8 {
        alloc_tagged(
            TAG_STR,
            lin_string_from_bytes(s.as_ptr(), s.len() as u32) as u64,
        )
    }

    unsafe fn tv(p: *mut u8) -> *const TaggedVal {
        p as *const TaggedVal
    }

    type Fields = [(&'static str, TaggedVal)];

    unsafe fn field(fields: &Fields, key: &str) -> TaggedVal {
        fields.iter().find(|(k, _)| *k == key).unwrap_or_else(|| panic!("field {key} missing")).1
    }

    unsafe fn map_str(fields: &Fields, key: &str) -> String {
        let tv = field(fields, key);
        assert_eq!(tv.tag, TAG_STR, "field {key} not a string");
        let ls = tv.payload as *const LinString;
        let slice = std::slice::from_raw_parts((*ls).data.as_ptr(), (*ls).len as usize);
        std::str::from_utf8(slice).unwrap().to_owned()
    }

    unsafe fn map_i32(fields: &Fields, key: &str) -> i32 {
        let tv = field(fields, key);
        assert_eq!(tv.tag, TAG_INT32);
        tv.payload as i32
    }

    unsafe fn release(fields: MatchFields) {
        for (_, tv) in &fields {
            crate::tagged::release_tagged_payload_pub(tv);
        }
    }


    #[test]
    fn cursor_offsets_match_a_count_from_the_start() {
        let s = "é a🎉 bb éé ccc";
        let re = Regex::new(r"\w+|🎉|\b|").unwrap();
        let mut cursor = CpCursor::default();
        for m in re.find_iter(s) {
            for off in [m.start(), m.end()] {
                assert_eq!(cursor.to_cp(s, off), s[..off].chars().count() as i32);
            }
        }
    }

    #[test]
    fn compile_ok_and_bad() {
        unsafe {
            let h = lin_regex_compile(lin_str("[0-9]+"));
            assert_eq!((*tv(h)).tag, crate::tagged::TAG_HANDLE);
            assert_ne!((*tv(h)).payload, 0);
            // A second owner keeps the pattern alive after the box (and its reference) is released;
            // the last release frees it.
            let raw = (*tv(h)).payload as *const u8;
            crate::async_rt::handle_retain(raw);
            lin_tagged_release(h);
            assert_eq!((*(raw as *const LinRegex)).rc.load(std::sync::atomic::Ordering::Relaxed), 1);
            assert!((&(*(raw as *const LinRegex)).re).unicode.is_match("42"));
            crate::async_rt::handle_release(raw);

            let bad = lin_regex_compile(lin_str("(unbalanced"));
            assert_eq!((*tv(bad)).tag, TAG_MAP);
            // backreferences rejected
            let br = lin_regex_compile(lin_str(r"(\w+)\1"));
            assert_eq!((*tv(br)).tag, TAG_MAP);
        }
    }

    #[test]
    fn is_match_and_find_offsets() {
        unsafe {
            let h = lin_regex_compile(lin_str("[a-z]+"));
            assert_eq!(lin_regex_is_match(h, lin_str("  hello world")), 1);
            assert_eq!(lin_regex_is_match(h, lin_str("123")), 0);

            let m = find_fields(h, lin_str("  hello world")).unwrap();
            assert_eq!(map_str(&m, "text"), "hello");
            assert_eq!(map_i32(&m, "start"), 2);
            assert_eq!(map_i32(&m, "end"), 7);
            release(m);
            assert!(find_fields(h, lin_str("123")).is_none());
            let all = find_all_fields(h, lin_str("ab 12 cd"));
            assert_eq!(all.len(), 2);
            assert_eq!(map_str(&all[1], "text"), "cd");
            for m in all {
                release(m);
            }
        }
    }

    #[test]
    fn codepoint_offsets_multibyte() {
        unsafe {
            let h = lin_regex_compile(lin_str("café"));
            // "a café here": 'café' starts at codepoint 2 (bytes 2), ends at codepoint 6.
            let m = find_fields(h, lin_str("a café here")).unwrap();
            assert_eq!(map_str(&m, "text"), "café");
            assert_eq!(map_i32(&m, "start"), 2);
            assert_eq!(map_i32(&m, "end"), 6);
            release(m);

            // An emoji before the match shifts codepoint vs byte offsets apart.
            let h2 = lin_regex_compile(lin_str("end"));
            let m2 = find_fields(h2, lin_str("🎉 the end")).unwrap();
            // "🎉 the " = codepoints: 🎉(1) space(2) t(3)h(4)e(5) space(6) -> "end" at cp 6.
            assert_eq!(map_i32(&m2, "start"), 6);
            assert_eq!(map_i32(&m2, "end"), 9);
            release(m2);
        }
    }

    #[test]
    fn replace_and_split() {
        unsafe {
            let h = lin_regex_compile(lin_str(r"\s+"));
            let r1 = lin_regex_replace(h, lin_str("a   b   c"), lin_str("_"), 0);
            let slice = std::slice::from_raw_parts((*r1).data.as_ptr(), (*r1).len as usize);
            assert_eq!(std::str::from_utf8(slice).unwrap(), "a_b   c");
            lin_string_release(r1);

            let split = lin_regex_split(h, lin_str("the   quick\tbrown")) as *mut crate::array::LinArray;
            assert_eq!(crate::array::lin_array_length(split), 3);
            crate::array::lin_array_release(split);

            // named-capture substitution
            let hd = lin_regex_compile(lin_str(r"(?P<y>\d{4})-(?P<m>\d{2})-(?P<d>\d{2})"));
            let rd = lin_regex_replace(hd, lin_str("2026-06-07"), lin_str("${d}/${m}/${y}"), 1);
            let sl = std::slice::from_raw_parts((*rd).data.as_ptr(), (*rd).len as usize);
            assert_eq!(std::str::from_utf8(sl).unwrap(), "07/06/2026");
            lin_string_release(rd);
        }
    }

    #[test]
    fn the_ascii_form_matches_as_the_unicode_form_does() {
        let atoms = [
            r"a", r"k", r"s", r"K", r"S", r"1", r" ", r"-", r"_", r"é", r"\d", r"\D", r"\w", r"\W", r"\s", r"\S",
            r"\b", r"\B", r"\b{start}", r"\b{end}", r"\<", r"\>", r"\b{start-half}", r"\b{end-half}", r".", r"^", r"$",
            r"\A", r"\z", r"[a-z]", r"[^a-z]", r"[^\d]", r"[\w&&[^a]]", r"[\s\S]", r"[[:alpha:]]", r"[[:^space:]]",
            r"[^[:word:]]", r"[k-s]", r"\n", r"\t", r"\.", r"(a|k)", r"(\w+)", r"(?P<n>\d)", r"(?:s )", r"(?i:k)",
            r"(?i:s)", r"(?i)", r"(?m)", r"(?s)", r"(?R)", r"(?x) a ", r"(?U)", r"|", r"()",
        ];
        let repeats = ["", "", "", "*", "+", "?", "{2}", "{1,3}", "*?", "+?"];
        let alphabet = b"aAkKsSz019 _-.\n\r\t\x0b\x0c\x00\x1c\x1f\x7f!|()[]";
        let mut seed = 0x2545_f491_4f6c_dd1d_u64;
        let mut next = move |n: usize| {
            seed ^= seed << 13;
            seed ^= seed >> 7;
            seed ^= seed << 17;
            (seed % n as u64) as usize
        };
        let mut compared = 0;
        for _ in 0..6000 {
            let pattern: String =
                (0..1 + next(6)).map(|_| format!("{}{}", atoms[next(atoms.len())], repeats[next(repeats.len())])).collect();
            let Ok(unicode) = Regex::new(&pattern) else { continue };
            if !may_have_ascii_form(&pattern) {
                assert!(!pattern.is_ascii());
                continue;
            }
            let Some(ascii) = ascii_form(&pattern) else { continue };
            compared += 1;
            for _ in 0..40 {
                let text: String = (0..next(24)).map(|_| alphabet[next(alphabet.len())] as char).collect();
                let case = format!("pattern {pattern:?} text {text:?}");
                let (u, a) = (Form::Unicode(&unicode), Form::Ascii(&ascii));
                assert_eq!(u.is_match(&text), a.is_match(&text), "{case}");
                let first = |form: Form| form.captures(&text).map(|c| spans(&c, &unicode));
                assert_eq!(first(u), first(a), "{case}");
                let every = |form: Form| {
                    let mut all = Vec::new();
                    form.for_each_captures(&text, |c| all.push(spans(&c, &unicode)));
                    all
                };
                assert_eq!(every(u), every(a), "{case}");
                for all in [false, true] {
                    let replacement = "<$0|$1|${n}|é$$>";
                    assert_eq!(u.replace(&text, replacement, all), a.replace(&text, replacement, all), "{case}");
                }
                let pieces = |form: Form| {
                    let mut out = Vec::new();
                    form.split(&text, |p| out.push(p.to_owned()));
                    out
                };
                assert_eq!(pieces(u), pieces(a), "{case}");
            }
        }
        assert!(compared > 2000, "only {compared} patterns compared");
    }

    fn spans(found: &Found, re: &Regex) -> (Vec<Option<Range<usize>>>, Vec<Option<Range<usize>>>) {
        (
            (0..re.captures_len()).map(|i| found.get(i)).collect(),
            re.capture_names().flatten().map(|n| found.name(n)).collect(),
        )
    }

    #[test]
    fn the_ascii_form_is_built_after_enough_ascii_text_and_only_used_for_it() {
        unsafe {
            let re = compiled(r"^(\w+)\s(\d+)").unwrap();
            let line = lin_str("abc 12");
            let h = alloc_tagged(
                crate::tagged::TAG_HANDLE,
                Box::into_raw(Box::new(LinRegex {
                    kind: crate::async_rt::HANDLE_KIND_REGEX,
                    rc: std::sync::atomic::AtomicU32::new(1),
                    re: re.clone(),
                })) as u64,
            );
            assert_eq!(lin_regex_is_match(h, line), 1);
            assert!(re.ascii.get().is_none());
            for _ in 0..ASCII_AFTER_BYTES / 4 {
                lin_regex_is_match(h, line);
            }
            assert!(matches!(re.ascii.get(), Some(Some(_))));
            assert_eq!(lin_regex_is_match(h, lin_str("é ١٢")), 1);
            assert!(compiled(r"\p{L}+").unwrap().ascii.get().is_some_and(Option::is_none));
            assert!(compiled("(?i)\u{212a}").unwrap().ascii.get().is_some_and(Option::is_none));
        }
    }

}
