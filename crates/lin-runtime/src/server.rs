use crate::map::{lin_map_alloc, map_store, map_value_bytes, LinMap};
use crate::tagged::{TaggedVal, TAG_STR, TAG_MAP, TAG_INT32, alloc_tagged};
use crate::fs::{borrow_lin_str, make_string, make_error_tagged};
use crate::string::{LinString, lin_string_release};
use std::io::{Read, Write};
use std::net::{TcpListener, TcpStream};
use std::time::Duration;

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
// A minimal, dependency-free HTTP/1.1 server. `lin_serve` binds a TCP listener,
// then serves connections SEQUENTIALLY (one request at a time): read + parse the
// request, build an HttpRequest object, invoke the Lin handler closure, read the
// returned HttpResponse object, and write it back on the wire.
//
// The handler closure is invoked through the same raw fn/env ABI the async/worker
// runtime uses (`extern "C-unwind"`, env-or-no-env), inside a fault-isolation
// boundary so a faulting handler yields a 500 rather than killing the server. The
// handler `env_ptr` lives for the whole server (single serving thread, sequential)
// and is NOT deep-copied or freed between requests — unlike async's per-spawn env.
// ---------------------------------------------------------------------------

/// A parsed HTTP request line + headers + body.
pub(crate) struct ParsedRequest {
    pub method: String,
    pub path: String,
    pub query: String,
    pub headers: Vec<(String, String)>,
    pub body: String,
}

/// Parse a raw HTTP request (request line + headers + optional body) from `buf`.
/// `header_end` is the index of the `\r\n\r\n` that terminates the header block;
/// bytes after it are the body. Returns `None` on a malformed request line.
pub(crate) fn parse_http_request(buf: &[u8], header_end: usize) -> Option<ParsedRequest> {
    let head = std::str::from_utf8(&buf[..header_end]).ok()?;
    let mut lines = head.split("\r\n");

    // Request line: METHOD SP target SP HTTP/1.1
    let request_line = lines.next()?;
    let mut parts = request_line.split_whitespace();
    let method = parts.next()?.to_string();
    let target = parts.next()?.to_string();
    // HTTP version is parts.next(); ignored.

    let (path, query) = match target.split_once('?') {
        Some((p, q)) => (p.to_string(), q.to_string()),
        None => (target, String::new()),
    };

    let mut headers: Vec<(String, String)> = Vec::new();
    for line in lines {
        if line.is_empty() {
            break;
        }
        if let Some((name, value)) = line.split_once(':') {
            headers.push((name.trim().to_string(), value.trim().to_string()));
        }
    }

    // Body: whatever was read past the header terminator (the caller has already
    // ensured Content-Length bytes are present).
    let body_start = header_end + 4; // skip the "\r\n\r\n"
    let body = if body_start <= buf.len() {
        String::from_utf8_lossy(&buf[body_start..]).into_owned()
    } else {
        String::new()
    };

    Some(ParsedRequest { method, path, query, headers, body })
}

/// Locate the end of the header block (index of the start of `\r\n\r\n`) within `buf`.
fn find_header_end(buf: &[u8]) -> Option<usize> {
    buf.windows(4).position(|w| w == b"\r\n\r\n")
}

/// Read a full HTTP request from `stream`: the header block, then the body per
/// `Content-Length`. Returns the raw bytes and the header-block end index, or
/// `None` on EOF/timeout/error before a complete header block arrived.
fn read_request(stream: &mut TcpStream) -> Option<(Vec<u8>, usize)> {
    let mut buf: Vec<u8> = Vec::with_capacity(1024);
    let mut chunk = [0u8; 4096];

    // Phase 1: read until we have the full header block.
    let mut searched = 0;
    let header_end = loop {
        if let Some(pos) = find_header_end(&buf[searched..]) {
            break searched + pos;
        }
        searched = buf.len().saturating_sub(3);
        match stream.read(&mut chunk) {
            Ok(0) => return None, // peer closed before headers completed
            Ok(n) => buf.extend_from_slice(&chunk[..n]),
            Err(_) => return None,
        }
        if buf.len() > 1024 * 1024 {
            return None; // header block too large; bail
        }
    };

    // Phase 2: read the body if Content-Length says so.
    let content_length = {
        let head = std::str::from_utf8(&buf[..header_end]).unwrap_or("");
        head.split("\r\n")
            .filter_map(|l| l.split_once(':'))
            .find(|(n, _)| n.trim().eq_ignore_ascii_case("content-length"))
            .and_then(|(_, v)| v.trim().parse::<usize>().ok())
            .unwrap_or(0)
    };

    let body_start = header_end + 4;
    let want_total = body_start + content_length;
    while buf.len() < want_total {
        match stream.read(&mut chunk) {
            Ok(0) => break, // peer closed early; serve what we have
            Ok(n) => buf.extend_from_slice(&chunk[..n]),
            Err(_) => break,
        }
    }

    Some((buf, header_end))
}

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

/// Serialize a Lin HttpResponse object (a `TaggedVal*(TAG_MAP or TAG_RECORD)`) into an HTTP/1.1
/// wire response. Reads `status` (Int32, default 200), `headers` (TAG_MAP), and
/// `body` (Str). An error-shaped object (`{ "type": "error", ... }`) or a
/// missing/ill-typed value yields a 500.
unsafe fn serialize_response(resp: *const u8) -> Vec<u8> {
    if resp.is_null() {
        return wire_response(500, &[], "Internal Server Error");
    }
    let tv = resp as *const TaggedVal;
    let (map, map_owned) = match response_to_map(tv) {
        Some(pair) => pair,
        None => return wire_response(500, &[], "Internal Server Error"),
    };

    // Error-shaped result → 500.
    if let Some(t) = map_get_string(map, "type") {
        if t == "error" {
            let msg = map_get_string(map, "message").unwrap_or_else(|| "error".to_string());
            if map_owned { crate::map::lin_map_release(map as *mut LinMap); }
            return wire_response(500, &[], &msg);
        }
    }

    let status = map_get_i32(map, "status").unwrap_or(200);
    let body = map_get_string(map, "body").unwrap_or_default();

    // headers nested map → Vec<(name, value)>
    let mut headers: Vec<(String, String)> = Vec::new();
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
        if !(*hmap).order.is_null() {
            let len = (*hmap).len as usize;
            for i in 0..len {
                let key_bits = *(*hmap).order.add(i);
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
    wire_response(status, &headers, &body)
}

/// Format an HTTP/1.1 response. Always sets Content-Length; adds Connection: close
/// so the sequential server can close the socket after each response.
fn wire_response(status: i32, headers: &[(String, String)], body: &str) -> Vec<u8> {
    let reason = reason_phrase(status);
    let mut out = format!("HTTP/1.1 {} {}\r\n", status, reason);
    let mut saw_content_length = false;
    for (name, value) in headers {
        if name.eq_ignore_ascii_case("content-length") {
            saw_content_length = true;
        }
        out.push_str(&format!("{}: {}\r\n", name, value));
    }
    if !saw_content_length {
        out.push_str(&format!("Content-Length: {}\r\n", body.len()));
    }
    out.push_str("Connection: close\r\n");
    out.push_str("\r\n");
    let mut bytes = out.into_bytes();
    bytes.extend_from_slice(body.as_bytes());
    bytes
}

fn reason_phrase(status: i32) -> &'static str {
    match status {
        200 => "OK",
        201 => "Created",
        204 => "No Content",
        301 => "Moved Permanently",
        302 => "Found",
        304 => "Not Modified",
        400 => "Bad Request",
        401 => "Unauthorized",
        403 => "Forbidden",
        404 => "Not Found",
        405 => "Method Not Allowed",
        500 => "Internal Server Error",
        503 => "Service Unavailable",
        _ => "OK",
    }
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

/// Start an HTTP/1.1 server on `port` and serve requests sequentially, calling
/// `handler` for each. `handler_*` is the Lin handler closure `(HttpRequest) -> HttpResponse`.
/// Blocks forever; returns only on bind failure (as an `Error` object).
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

    for incoming in listener.incoming() {
        let mut stream = match incoming {
            Ok(s) => s,
            Err(_) => continue,
        };
        // A slow/half-open client must not wedge the sequential loop forever.
        let _ = stream.set_read_timeout(Some(Duration::from_secs(30)));

        let parsed = match read_request(&mut stream) {
            Some((buf, header_end)) => parse_http_request(&buf, header_end),
            None => None,
        };

        let wire = match parsed {
            Some(req) => {
                // The handler borrows the request object and returns an owned result, the same
                // convention as a worker's message handler.
                let req_obj = build_request_object(&req);
                let outcome = crate::fault::with_async_boundary(|| {
                    call_serve_handler(handler_fn, handler_env, has_env, req_obj)
                });
                match outcome {
                    Ok(resp) => {
                        let wire = serialize_response(resp);
                        crate::async_rt::release_handler_temps(req_obj, resp);
                        wire
                    }
                    Err(_) => {
                        crate::async_rt::release_handler_temps(req_obj, std::ptr::null_mut());
                        wire_response(500, &[], "Internal Server Error")
                    }
                }
            }
            None => wire_response(400, &[], "Bad Request"),
        };

        let _ = stream.write_all(&wire);
        let _ = stream.flush();
        // Connection: close — drop the stream to close the socket.
    }

    std::ptr::null_mut()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn parse(raw: &[u8]) -> Option<ParsedRequest> {
        let header_end = find_header_end(raw)?;
        parse_http_request(raw, header_end)
    }

    #[test]
    fn parses_simple_get() {
        let r = parse(b"GET /hello HTTP/1.1\r\nHost: x\r\n\r\n").unwrap();
        assert_eq!(r.method, "GET");
        assert_eq!(r.path, "/hello");
        assert_eq!(r.query, "");
        assert!(r.headers.iter().any(|(n, v)| n == "Host" && v == "x"));
        assert_eq!(r.body, "");
    }

    #[test]
    fn parses_path_and_query() {
        let r = parse(b"GET /users/1?verbose=true HTTP/1.1\r\n\r\n").unwrap();
        assert_eq!(r.path, "/users/1");
        assert_eq!(r.query, "verbose=true");
    }

    #[test]
    fn parses_body() {
        let raw = b"POST /api HTTP/1.1\r\nContent-Length: 5\r\n\r\nhello";
        let r = parse(raw).unwrap();
        assert_eq!(r.method, "POST");
        assert_eq!(r.body, "hello");
    }

    #[test]
    fn malformed_request_line_is_none() {
        // Empty request line yields no method/target.
        assert!(parse(b"\r\n\r\n").is_none());
    }

    #[test]
    fn wire_response_has_content_length() {
        let bytes = wire_response(200, &[], "ok");
        let s = String::from_utf8(bytes).unwrap();
        assert!(s.starts_with("HTTP/1.1 200 OK\r\n"));
        assert!(s.contains("Content-Length: 2\r\n"));
        assert!(s.ends_with("\r\nok"));
    }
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
