/// HTTP fetch intrinsics for compiled Lin programs.
use crate::fs::{make_string, resolve_lin_str};
use crate::map::{lin_map_alloc, map_store, LinMap};
use crate::string::lin_string_release;
use crate::tagged::{TAG_INT32, TAG_STR};
use crate::tagged::TaggedVal;

/// The largest response body a Lin `String` can hold with an `Int32` length.
const MAX_BODY_BYTES: u64 = i32::MAX as u64;

/// Response headers that describe the connection rather than the response.
const HOP_BY_HOP_HEADERS: [&str; 8] = [
    "connection", "keep-alive", "proxy-authenticate", "proxy-connection", "te", "trailer", "transfer-encoding", "upgrade",
];

/// The agent that keeps connections open between requests. Only requests that are safe to send
/// twice use it: the server may close an idle connection as the request is written, and only such
/// a request can then be sent again.
fn pooled_agent() -> &'static ureq::Agent {
    static AGENT: std::sync::OnceLock<ureq::Agent> = std::sync::OnceLock::new();
    AGENT.get_or_init(|| ureq::AgentBuilder::new().max_idle_connections(64).max_idle_connections_per_host(32).build())
}

fn request(method: &str, url: &str, has_body: bool) -> ureq::Request {
    if !has_body && matches!(method, "GET" | "HEAD" | "OPTIONS") {
        pooled_agent().request(method, url)
    } else {
        ureq::request(method, url)
    }
}

/// The `{ String: String }` map of a response's headers, given in wire order with lowercased names
/// and repeated headers already joined. A `Content-Length` that does not describe `body_len` (the
/// body is decoded as UTF-8) is left out.
unsafe fn response_headers(headers: &[(String, String)], body_len: Option<usize>) -> *mut LinMap {
    let map = lin_map_alloc(headers.len().max(1) as u32, 0);
    for (name, value) in headers {
        if value.is_empty() || HOP_BY_HOP_HEADERS.contains(&name.as_str()) {
            continue;
        }
        if name == "content-length" && body_len.is_some_and(|len| value.parse() != Ok(len)) {
            continue;
        }
        let key = make_string(name);
        let text = make_string(value);
        let mut tv: TaggedVal = std::mem::zeroed();
        tv.tag = TAG_STR;
        tv.payload = text as u64;
        map_store(map, key, &tv);
        lin_string_release(key);
        lin_string_release(text);
    }
    map
}

fn read_body(reader: impl std::io::Read, limit: u64) -> Result<String, String> {
    use std::io::Read;
    let mut bytes = Vec::new();
    let mut reader = reader.take(limit + 1);
    crate::out_of_memory::recoverable(|| reader.read_to_end(&mut bytes))
        .map_err(|e| format!("failed to read the response body: {e}"))?;
    if bytes.len() as u64 > limit {
        return Err(format!("response body is larger than {limit} bytes"));
    }
    let text = match String::from_utf8(bytes) {
        Ok(text) => text,
        Err(e) => String::from_utf8_lossy(e.as_bytes()).into_owned(),
    };
    if crate::string::string_len(text.len()).is_none() {
        return Err("response body is larger than 4 GB, the most a String can hold".to_string());
    }
    Ok(text)
}

/// An `HttpResponse | Error` success value (PERFORMANCE.md § Runtime-built records): `{ status, headers, body }` in the caller's
/// sealed `HttpResponse` layout, boxed as `TAG_RECORD`.
unsafe fn make_response_object(resp: ureq::Response, is_head: bool, named_desc: *const u8, heap_desc: *const u8) -> *mut u8 {
    use crate::sealed::fv;
    let status = resp.status();
    // The headers are read before the body, which consumes the response.
    let names = resp.headers_names();
    let mut seen = std::collections::HashSet::new();
    let kept: Vec<(String, String)> = names
        .iter()
        .filter(|name| seen.insert(name.as_str()))
        .map(|name| (name.clone(), resp.all(name).join(", ")))
        .collect();
    let body = match read_body(resp.into_reader(), MAX_BODY_BYTES) {
        Ok(body) => body,
        Err(e) => return make_error_object(&e),
    };
    let headers = response_headers(&kept, (!is_head).then_some(body.len()));
    let fields = [
        ("status", fv::int32(status as i32)),
        ("headers", fv::map(headers)),
        ("body", fv::str(&body)),
    ];
    crate::sealed::boxed_record_from_fields(&fields, named_desc, heap_desc)
}

unsafe fn make_error_object(msg: &str) -> *mut u8 {
    crate::fs::make_error_tagged(msg)
}

/// True for an RFC 9110 `token` (one or more `tchar`s): the grammar of both header field names
/// and request methods.
pub(crate) fn is_http_token(s: &str) -> bool {
    !s.is_empty() && s.bytes().all(|b| b.is_ascii_alphanumeric() || b"!#$%&'*+-.^_`|~".contains(&b))
}

/// Headers the HTTP client owns. They frame the message (`Content-Length`, `Transfer-Encoding`) or
/// route it (`Host`). Letting a caller set them would allow request smuggling, for example a short
/// `Content-Length` that leaves the rest of the body on the wire as a second request. It would also
/// allow redirecting the request, or sending two conflicting `Host` lines.
const RESERVED_HEADERS: [&str; 3] = ["content-length", "transfer-encoding", "host"];

/// Render one header value. Strings are sent as-is, and numbers and booleans are converted the
/// way `toString` would. A `null` value means "no header" (`Ok(None)`). Any other value (an array,
/// a map, a record) is rejected rather than being silently dropped or stringified as JSON.
unsafe fn header_value_string(name: &str, v: *const TaggedVal) -> Result<Option<String>, String> {
    use crate::tagged::{TAG_BOOL, TAG_FLOAT32, TAG_FLOAT64, TAG_INT64, TAG_NULL, TAG_UINT64};
    if v.is_null() || (*v).tag == TAG_NULL {
        return Ok(None);
    }
    let value = match (*v).tag {
        TAG_STR => {
            let s = (*v).payload as *const crate::string::LinString;
            String::from_utf8_lossy(std::slice::from_raw_parts((*s).data.as_ptr(), (*s).len as usize)).into_owned()
        }
        TAG_INT32 | TAG_INT64 | TAG_UINT64 | TAG_FLOAT32 | TAG_FLOAT64 | TAG_BOOL => {
            let ls = crate::string::lin_tagged_to_string(v);
            let s = (*ls).as_str().to_string();
            lin_string_release(ls);
            s
        }
        _ => return Err(format!("header \"{name}\" must be a String")),
    };
    if value.bytes().any(|b| b == b'\r' || b == b'\n' || b == 0) {
        return Err(format!("header \"{name}\" contains a line break or NUL"));
    }
    // Only visible ASCII, space and tab are allowed. The message never echoes the value, which may
    // be a secret such as an `Authorization` token.
    if !value.bytes().all(|b| b == b' ' || b == b'\t' || (0x21..=0x7e).contains(&b)) {
        return Err(format!("header \"{name}\" must contain only visible ASCII characters"));
    }
    Ok(Some(value))
}

/// Read `options.headers` into `(name, value)` pairs, in insertion order. `options` and `headers`
/// may each be an open map (TAG_MAP) or a sealed record (TAG_RECORD): `HttpOptions` is a typed
/// record, and a header record literal such as `{ "Content-Type": "application/json" }` stays a
/// record. A missing or `null` `headers` sends no extra headers.
unsafe fn opts_headers(opts: *const TaggedVal) -> Result<Vec<(String, String)>, String> {
    use crate::map::{map_value, map_value_bytes, lin_map_release, LinMap, KEY_KIND_STRING};
    use crate::tagged::TAG_NULL;
    let Some((omap, omap_owned)) = crate::server::response_to_map(opts) else {
        return Ok(Vec::new());
    };
    let htv = map_value_bytes(omap, b"headers".as_ptr(), 7).filter(|htv| htv.tag != TAG_NULL);
    let result = match htv {
        None => Ok(Vec::new()),
        Some(htv) => match crate::server::response_to_map(&htv) {
            None => Err("options.headers must be a { String: String } map".to_string()),
            Some((hmap, hmap_owned)) => {
                let mut out = Vec::new();
                let mut seen = std::collections::HashSet::new();
                let mut err = None;
                if (*hmap).len > 0 && (*hmap).key_kind != KEY_KIND_STRING {
                    err = Some("options.headers must be a { String: String } map".to_string());
                } else if !(*hmap).order.is_null() {
                    for i in 0..(*hmap).len as usize {
                        let key = crate::map::order_key(hmap, i) as *const crate::string::LinString;
                        if key.is_null() {
                            continue;
                        }
                        let name = String::from_utf8_lossy(std::slice::from_raw_parts((*key).data.as_ptr(), (*key).len as usize)).into_owned();
                        if !is_http_token(&name) {
                            err = Some(format!("invalid header name \"{name}\""));
                            break;
                        }
                        let lower = name.to_ascii_lowercase();
                        if RESERVED_HEADERS.contains(&lower.as_str()) {
                            err = Some(format!("header \"{name}\" is set by the HTTP client and cannot be overridden"));
                            break;
                        }
                        if !seen.insert(lower) {
                            err = Some(format!("duplicate header \"{name}\" (header names are case-insensitive)"));
                            break;
                        }
                        let value = map_value(hmap, key);
                        match header_value_string(&name, value.as_ref().map_or(std::ptr::null(), |value| value)) {
                            Ok(Some(v)) => out.push((name, v)),
                            Ok(None) => {}
                            Err(e) => {
                                err = Some(e);
                                break;
                            }
                        }
                    }
                }
                if hmap_owned {
                    lin_map_release(hmap as *mut LinMap);
                }
                match err {
                    Some(e) => Err(e),
                    None => Ok(out),
                }
            }
        }
    };
    if omap_owned {
        lin_map_release(omap as *mut LinMap);
    }
    result
}

/// HTTP GET fetch. url is a LinString* or TaggedVal*(Str). Declared `=> HttpResponse | Error`, so
/// (PERFORMANCE.md § Runtime-built records) the call passes `HttpResponse`'s descriptors; the result is a boxed sealed
/// `{ status, headers, body }`, or `{ type: "error", message }` on a network error.
#[no_mangle]
pub unsafe extern "C-unwind" fn lin_http_fetch(url: *const u8, named_desc: *const u8, heap_desc: *const u8) -> *mut u8 {
    let url_str = match resolve_lin_str(url) {
        Some(s) => s,
        None => return make_error_object("invalid URL"),
    };
    match request("GET", &url_str, false).call() {
        Ok(resp) | Err(ureq::Error::Status(_, resp)) => make_response_object(resp, false, named_desc, heap_desc),
        Err(e) => make_error_object(&e.to_string()),
    }
}

/// HTTP fetch with options. url is LinString* or TaggedVal*(Str).
/// opts is a TaggedVal*(Object) with optional fields: method (Str), body (Str), headers (a
/// `{ String: String }` map or header record; see `opts_headers`). Returns same as lin_http_fetch,
/// or an error object for an invalid method or header (non-scalar value, bad name, a reserved or
/// duplicate header, or a value with anything but visible ASCII, space and tab). Same result ABI as
/// `lin_http_fetch` (PERFORMANCE.md § Runtime-built records).
#[no_mangle]
pub unsafe extern "C-unwind" fn lin_http_fetch_with(
    url: *const u8,
    opts: *const u8,
    named_desc: *const u8,
    heap_desc: *const u8,
) -> *mut u8 {
    let url_str = match resolve_lin_str(url) {
        Some(s) => s,
        None => return make_error_object("invalid URL"),
    };

    // Read opts fields from the options object via descriptor-walk (no intermediate LinMap).
    // TAG_MAP: use lin_map_get_bytes_into. TAG_RECORD: use lin_record_get_field (box_field_value walk).
    // Helper: read a TAG_STR field from opts by name. Returns owned box (must lin_tagged_release)
    // or null.
    unsafe fn opts_get_str_field(
        tv: *const TaggedVal,
        key_bytes: &[u8],
    ) -> *mut u8 {
        use crate::tagged::{TAG_MAP, TAG_RECORD, TAG_STR};
        if tv.is_null() { return std::ptr::null_mut(); }
        match (*tv).tag {
            TAG_MAP => {
                let map = (*tv).payload as *const crate::map::LinMap;
                if map.is_null() { return std::ptr::null_mut(); }
                let found = crate::map::map_value_bytes(map, key_bytes.as_ptr(), key_bytes.len() as u32);
                let Some(got) = found.filter(|got| got.tag == TAG_STR) else { return std::ptr::null_mut() };
                // Borrow-intern: retain the string and build an owned box so caller can release uniformly.
                let s = got.payload as *mut u8;
                crate::memory::lin_rc_retain(s as *mut u32);
                crate::tagged::alloc_tagged(TAG_STR, s as u64)
            }
            TAG_RECORD => {
                let sealed = (*tv).payload as *const u8;
                if sealed.is_null() { return std::ptr::null_mut(); }
                let boxed = crate::sealed::record_get_field_bytes(sealed, key_bytes);
                if boxed.is_null() { return std::ptr::null_mut(); }
                if (*(boxed as *const TaggedVal)).tag != TAG_STR {
                    crate::tagged::lin_tagged_release(boxed);
                    return std::ptr::null_mut();
                }
                boxed
            }
            crate::tagged::TAG_SUMNODE => {
                let key = crate::string::lin_string_from_bytes(key_bytes.as_ptr(), key_bytes.len());
                let boxed = crate::sumnode::lin_sumnode_get_field((*tv).payload as *mut u8, key);
                crate::string::lin_string_release(key);
                if boxed.is_null() { return std::ptr::null_mut(); }
                if (*(boxed as *const TaggedVal)).tag != TAG_STR {
                    crate::tagged::lin_tagged_release(boxed);
                    return std::ptr::null_mut();
                }
                boxed
            }
            _ => std::ptr::null_mut(),
        }
    }

    let opts_tv: *const TaggedVal = if opts.is_null() { std::ptr::null() } else { opts as *const TaggedVal };

    let method = {
        let boxed = opts_get_str_field(opts_tv, b"method");
        if boxed.is_null() {
            "GET".to_string()
        } else {
            let vs = (*(boxed as *const TaggedVal)).payload as *const crate::string::LinString;
            let vs_slice = std::slice::from_raw_parts((*vs).data.as_ptr(), (*vs).len as usize);
            let s = std::str::from_utf8(vs_slice).unwrap_or("GET").to_uppercase();
            crate::tagged::lin_tagged_release(boxed);
            s
        }
    };
    // The method is written into the request line verbatim, so anything other than a token (a
    // space, CR/LF) could inject a different request line or extra headers.
    if !is_http_token(&method) {
        return make_error_object("invalid HTTP method: it must be a token such as GET or POST");
    }

    let body_str: Option<String> = {
        let boxed = opts_get_str_field(opts_tv, b"body");
        if boxed.is_null() {
            None
        } else {
            let vs = (*(boxed as *const TaggedVal)).payload as *const crate::string::LinString;
            let vs_slice = std::slice::from_raw_parts((*vs).data.as_ptr(), (*vs).len as usize);
            let s = std::str::from_utf8(vs_slice).ok().map(|x| x.to_string());
            crate::tagged::lin_tagged_release(boxed);
            s
        }
    };

    let headers = match opts_headers(opts_tv) {
        Ok(h) => h,
        Err(e) => return make_error_object(&e),
    };

    let mut req = request(&method, &url_str, body_str.is_some());
    for (name, value) in &headers {
        req = req.set(name, value);
    }
    let result = if let Some(b) = body_str {
        req.send_string(&b)
    } else {
        req.call()
    };

    match result {
        Ok(resp) | Err(ureq::Error::Status(_, resp)) => make_response_object(resp, method == "HEAD", named_desc, heap_desc),
        Err(e) => make_error_object(&e.to_string()),
    }
}

#[cfg(test)]
mod tests {
    use super::read_body;

    #[test]
    fn a_body_over_the_limit_is_an_error() {
        assert_eq!(read_body(&b"abcd"[..], 4).as_deref(), Ok("abcd"));
        assert!(read_body(&b"abcde"[..], 4).is_err());
    }
}
