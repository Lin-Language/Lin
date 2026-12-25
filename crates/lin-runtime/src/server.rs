use crate::map::{lin_map_alloc, map_store, map_value_bytes, LinMap, KEY_KIND_STRING};
use crate::tagged::{TaggedVal, TAG_STR, TAG_MAP, TAG_INT32, alloc_tagged};
use crate::fs::{borrow_lin_str, make_string, make_error_tagged};
use crate::http_request::ParsedRequest;
use crate::http_serve::{Limits, Response};
use crate::string::{LinString, lin_string_release};
use std::net::TcpListener;

/// Whether `path` has as many `/`-separated segments as `pattern`, each equal to its own or standing
/// for a `:param`.
fn path_matches(pattern: &str, path: &str) -> bool {
    let mut segments = path.split('/');
    pattern.split('/').all(|pp| segments.next().is_some_and(|tp| pp.starts_with(':') || pp == tp))
        && segments.next().is_none()
}

/// Match a URL path against a pattern with `:param` segments.
/// Returns TaggedVal*(Object) with captured params on match, or null on mismatch.
/// pattern and path may be bare LinString* or TaggedVal*(Str).
#[no_mangle]
pub unsafe extern "C-unwind" fn lin_server_path_match(
    pattern: *const u8,
    path: *const u8,
) -> *mut u8 {
    let (Some(pattern), Some(path)) = (borrow_lin_str(pattern), borrow_lin_str(path)) else {
        return std::ptr::null_mut();
    };
    if !path_matches(pattern, path) {
        return std::ptr::null_mut();
    }

    let map = lin_map_alloc(4, 0);
    for (pp, tp) in pattern.split('/').zip(path.split('/')) {
        if let Some(param_name) = pp.strip_prefix(':') {
            let key = make_string(param_name);
            let val_str = make_string(tp);
            let mut tv: TaggedVal = std::mem::zeroed();
            tv.tag = TAG_STR;
            tv.payload = val_str as u64;
            map_store(map, key, &tv);
            lin_string_release(key);
            lin_string_release(val_str);
        }
    }

    alloc_tagged(TAG_MAP, map as u64)
}

// ---------------------------------------------------------------------------
// HTTP/1.1 server (`serve`, spec §25.5)
//
// `lin_serve` binds a TCP listener and hands it to the connection loop (`http_serve`), which calls
// back once per whole request. The handler closure is invoked through the same raw fn/env ABI the
// async/worker runtime uses (`extern "C-unwind"`, env-or-no-env), inside a fault-isolation
// boundary so a faulting handler yields a 500 rather than killing the server. The handler
// `env_ptr` lives for the whole server and is NOT deep-copied or freed between requests — unlike
// async's per-spawn env.
// ---------------------------------------------------------------------------

/// Build an HttpRequest map `{ method, path, query, headers, body }` as an owned
/// `TaggedVal*(Map)`. Mirrors the `{ status, headers, body }` construction in `http.rs`.
unsafe fn build_request_object(req: &ParsedRequest) -> *mut u8 {
    let map = lin_map_alloc(5, 0);

    let set_str = |m: *mut LinMap, key: &str, val: &str| {
        let k = make_string(key);
        let v = make_string(val);
        let mut tv: TaggedVal = std::mem::zeroed();
        tv.tag = TAG_STR;
        tv.payload = v as u64;
        map_store(m, k, &tv);
        lin_string_release(k);
        lin_string_release(v);
    };

    set_str(map, "method", &req.method);
    set_str(map, "path", &req.path);
    set_str(map, "query", &req.query);

    // headers: nested map of String -> String
    let headers_map = lin_map_alloc(req.headers.len().max(1) as u32, 0);
    for (name, value) in &req.headers {
        set_str(headers_map, name, value);
    }
    let headers_key = make_string("headers");
    let mut headers_tv: TaggedVal = std::mem::zeroed();
    headers_tv.tag = TAG_MAP;
    headers_tv.payload = headers_map as u64;
    map_store(map, headers_key, &headers_tv);
    lin_string_release(headers_key);
    // lin_map_set retains headers_map; drop our local +1
    crate::map::lin_map_release(headers_map);

    set_str(map, "body", &req.body);

    alloc_tagged(TAG_MAP, map as u64)
}

/// Read a String field from a LinMap by key bytes, if present and TAG_STR.
unsafe fn map_get_string(map: *const LinMap, key: &str) -> Option<String> {
    let tv = map_value_bytes(map, key.as_ptr(), key.len() as u32).filter(|tv| tv.tag == TAG_STR)?;
    let s = tv.payload as *const LinString;
    let slice = std::slice::from_raw_parts((*s).data.as_ptr(), (*s).len as usize);
    std::str::from_utf8(slice).ok().map(|x| x.to_string())
}

/// Read an Int32 field from a LinMap by key bytes, if present and TAG_INT32.
unsafe fn map_get_i32(map: *const LinMap, key: &str) -> Option<i32> {
    let tv = map_value_bytes(map, key.as_ptr(), key.len() as u32).filter(|tv| tv.tag == TAG_INT32)?;
    Some(tv.payload as i32)
}

/// Extract the LinMap from a TaggedVal that may be TAG_MAP or TAG_RECORD (sealed struct).
/// Returns (map ptr, owned: bool) where owned=true means caller must call lin_map_release.
/// TAG_RECORD: builds the map inline via record_walk_fields + map_store (no generic materialize).
pub(crate) unsafe fn response_to_map(tv: *const TaggedVal) -> Option<(*const LinMap, bool)> {
    use crate::tagged::{TAG_RECORD, TAG_MAP};
    if tv.is_null() { return None; }
    match (*tv).tag {
        TAG_MAP => {
            let map = (*tv).payload as *const LinMap;
            if map.is_null() { None } else { Some((map, false)) }
        }
        TAG_RECORD => {
            let sealed = (*tv).payload as *const u8;
            if sealed.is_null() { return None; }
            let named_desc = *((sealed.add(16)) as *const *const u8);
            if named_desc.is_null() {
                // No named descriptor — empty record.
                let map = lin_map_alloc(0, crate::map::KEY_KIND_STRING);
                return Some((map as *const LinMap, true));
            }
            // Count fields for the capacity hint.
            let field_count = u32::from_le_bytes([*named_desc, *named_desc.add(1), *named_desc.add(2), *named_desc.add(3)]) as u32;
            let map = crate::map::lin_map_alloc_mixed(field_count, crate::map::KEY_KIND_STRING);
            crate::sealed::record_walk_fields(named_desc, |name_bytes, offset, nkind, nested| {
                let key = crate::sealed::field_name_key(name_bytes);
                let boxed = crate::sealed::box_field_value(sealed, offset, nkind, nested);
                if boxed.is_null() {
                    use crate::tagged::{TaggedVal, TAG_NULL};
                    let tv_null = TaggedVal { tag: TAG_NULL, _pad: [0; 7], payload: 0 };
                    map_store(map, key, &tv_null);
                } else {
                    map_store(map, key, boxed as *const TaggedVal);
                    crate::tagged::lin_tagged_release(boxed);
                }
            });
            Some((map as *const LinMap, true))
        }
        crate::tagged::TAG_SUMNODE => {
            let map = crate::sumnode::lin_sumnode_materialize((*tv).payload as *mut u8) as *const LinMap;
            if map.is_null() { None } else { Some((map, true)) }
        }
        _ => None,
    }
}

/// Read a Lin HttpResponse object (a `TaggedVal*(TAG_MAP or TAG_RECORD)`): `status` (Int32,
/// default 200), `headers` (a map) and `body` (Str). An error-shaped object (`{ "type": "error",
/// ... }`), a missing or ill-typed value, or a header that cannot be written yields a 500.
unsafe fn read_response(resp: *const u8) -> Response {
    let failed = || Response::plain(500, "Internal Server Error");
    if resp.is_null() {
        return failed();
    }
    let tv = resp as *const TaggedVal;
    let (map, map_owned) = match response_to_map(tv) {
        Some(pair) => pair,
        None => return failed(),
    };

    // Error-shaped result → 500.
    if let Some(t) = map_get_string(map, "type") {
        if t == "error" {
            let msg = map_get_string(map, "message").unwrap_or_else(|| "error".to_string());
            if map_owned { crate::map::lin_map_release(map as *mut LinMap); }
            return Response::plain(500, &msg);
        }
    }

    let status = map_get_i32(map, "status").unwrap_or(200);
    let body = map_get_string(map, "body").unwrap_or_default();

    // headers nested map → Vec<(name, value)>
    let mut headers: Vec<(String, String)> = Vec::new();
    let mut ill_typed = false;
    let htv = map_value_bytes(map, b"headers".as_ptr(), 7);
    // headers may be TAG_MAP (open) or TAG_RECORD (sealed, e.g. { String: String } typed map).
    let hmap_opt = match &htv {
        None => None,
        Some(htv) if htv.tag == TAG_MAP => {
            let hm = htv.payload as *const LinMap;
            if hm.is_null() { None } else { Some((hm, false)) }
        }
        Some(htv) => response_to_map(htv),
    };
    if let Some((hmap, hmap_owned)) = hmap_opt {
        if (*hmap).len > 0 && (*hmap).key_kind != KEY_KIND_STRING {
            ill_typed = true;
        } else if !(*hmap).order.is_null() {
            let len = (*hmap).len as usize;
            for i in 0..len {
                let key_bits = crate::map::order_key(hmap, i);
                let key_s = key_bits as *const LinString;
                if key_s.is_null() { continue; }
                let kslice = std::slice::from_raw_parts((*key_s).data.as_ptr(), (*key_s).len as usize);
                let name = match std::str::from_utf8(kslice) {
                    Ok(s) => s.to_string(),
                    Err(_) => continue,
                };
                let Some(vtv) = crate::map::map_value(hmap, key_s) else { continue };
                if vtv.tag == TAG_STR {
                    let vs = vtv.payload as *const LinString;
                    let vslice = std::slice::from_raw_parts((*vs).data.as_ptr(), (*vs).len as usize);
                    if let Ok(v) = std::str::from_utf8(vslice) {
                        headers.push((name, v.to_string()));
                    }
                }
            }
        }
        if hmap_owned { crate::map::lin_map_release(hmap as *mut LinMap); }
    }

    if map_owned { crate::map::lin_map_release(map as *mut LinMap); }
    if ill_typed || !(200..=999).contains(&status) || !headers.iter().all(|(name, value)| sendable_header(name, value)) {
        return failed();
    }
    Response { status, headers, body, close: false }
}

/// Whether a response header can be written as one line: a line break in either part would add
/// header lines, or end the headers and start a body.
fn sendable_header(name: &str, value: &str) -> bool {
    crate::http::is_http_token(name) && !value.bytes().any(|b| matches!(b, b'\r' | b'\n' | 0))
}

/// Invoke a serve handler closure `(env?, req) -> resp` by raw fn/env pointers.
/// Mirrors `call_worker_handler` in `async_rt.rs` (same `extern "C-unwind"` ABI).
unsafe fn call_serve_handler(fn_ptr: *mut u8, env_ptr: *mut u8, has_env: u8, req: *mut u8) -> *mut u8 {
    if fn_ptr.is_null() {
        return std::ptr::null_mut();
    }
    if has_env != 0 {
        let call: unsafe extern "C-unwind" fn(*mut u8, *mut u8) -> *mut u8 = std::mem::transmute(fn_ptr);
        call(env_ptr, req)
    } else {
        let call: unsafe extern "C-unwind" fn(*mut u8) -> *mut u8 = std::mem::transmute(fn_ptr);
        call(req)
    }
}

/// Start an HTTP/1.1 server on `port` and call `handler` for each request, one at a time, on this
/// thread. `handler_*` is the Lin handler closure `(HttpRequest) -> HttpResponse`. Blocks forever;
/// returns only on bind failure (as an `Error` object).
#[no_mangle]
pub unsafe extern "C-unwind" fn lin_serve(
    handler_fn: *mut u8,
    handler_env: *mut u8,
    has_env: u8,
    port: i32,
) -> *mut u8 {
    crate::fault::install_quiet_fault_hook();

    let listener = match TcpListener::bind(("0.0.0.0", port as u16)) {
        Ok(l) => l,
        Err(e) => return make_error_tagged(&format!("failed to bind port {}: {}", port, e)),
    };

    crate::http_serve::serve_connections(listener, Limits::standard(), |req| {
        // The handler borrows the request object and returns an owned result, the same
        // convention as a worker's message handler.
        let req_obj = build_request_object(req);
        let outcome = crate::fault::with_async_boundary(|| {
            call_serve_handler(handler_fn, handler_env, has_env, req_obj)
        });
        match outcome {
            Ok(resp) => {
                let response = read_response(resp);
                crate::async_rt::release_handler_temps(req_obj, resp);
                response
            }
            Err(_) => {
                crate::async_rt::release_handler_temps(req_obj, std::ptr::null_mut());
                Response { close: true, ..Response::plain(500, "Internal Server Error") }
            }
        }
    });

    std::ptr::null_mut()
}

#[cfg(test)]
mod path_match_tests {
    use super::path_matches;

    #[test]
    fn segments_match_one_for_one() {
        for (pattern, path, expected) in [
            ("/", "/", true),
            ("", "", true),
            ("/a", "/a", true),
            ("/a", "/a/", false),
            ("/a/", "/a", false),
            ("/:x", "/", true),
            ("/:x", "//", false),
            ("/a/:x/c", "/a//c", true),
            ("/a/:x", "/a/b/c", false),
            ("/a/b", "/a", false),
            ("/*", "/a", false),
            ("/a%20b", "/a b", false),
        ] {
            assert_eq!(path_matches(pattern, path), expected, "{pattern:?} {path:?}");
        }
    }
}

#[cfg(test)]
mod response_tests {
    use super::*;

    #[test]
    fn an_int_keyed_headers_map_is_a_server_error() {
        unsafe {
            for kind in [crate::map::KEY_KIND_INT, crate::map::KEY_KIND_NARROW, crate::map::KEY_KIND_DENSE] {
                let headers = lin_map_alloc(4, kind);
                crate::map::lin_map_set_int(headers, 1, &TaggedVal { tag: TAG_INT32, _pad: [0; 7], payload: 2 });
                let response = lin_map_alloc(4, 0);
                let key = make_string("headers");
                map_store(response, key, &TaggedVal { tag: TAG_MAP, _pad: [0; 7], payload: headers as u64 });
                lin_string_release(key);
                crate::map::lin_map_release(headers);
                let boxed = alloc_tagged(TAG_MAP, response as u64);
                assert_eq!(read_response(boxed).status, 500);
                crate::tagged::lin_tagged_release(boxed);
            }
        }
    }
}
