//! `std/url` runtime support: RFC 3986 URL parsing/splitting and reference resolution.
//!
//! The contract is **non-normalising and non-decoding**: `lin_url_parse` splits the input
//! into its raw component substrings exactly as they appeared (percent-escapes preserved,
//! case preserved except the scheme which RFC 3986 §3.1 defines as case-insensitive and we
//! lowercase), so the pure-Lin `build` can reproduce the input byte-for-byte. The `url` crate
//! is used ONLY for `lin_url_join`, where the WHATWG/RFC 3986 §5 reference-resolution
//! algorithm (dot-segment removal, merge-paths, scheme-relative/absolute-path/relative-path
//! precedence) is the correctness-critical part worth borrowing from a battle-tested crate.
//!
//! `parse` deliberately does NOT route through the `url` crate, because that crate normalises
//! (resolves dot-segments, may percent-encode, fills in nothing but reorders/cleans) and would
//! break the `build(parse(s)) == s` round-trip guarantee.

use crate::fs::{make_error_tagged, resolve_lin_str};
use crate::string::{lin_string_from_bytes, LinString};

/// The split result: each Option is None when the component was absent, Some(raw substring)
/// when present (which may be the empty string, e.g. an empty query in `http://h/?`).
struct UrlParts {
    scheme: String,        // already lowercased; "" if relative reference
    userinfo: Option<String>,
    host: String,          // "" if no authority
    port: Option<i32>,
    path: String,          // may be ""
    query: Option<String>, // WITHOUT leading '?'
    fragment: Option<String>, // WITHOUT leading '#'
    has_authority: bool,
}

/// Validate that every `%` in `s` is followed by exactly two ASCII hex digits, and that there
/// are no raw control bytes (0x00-0x1F, 0x7F) or spaces. Returns an error message on failure.
fn validate_component(s: &str, what: &str) -> Result<(), String> {
    let bytes = s.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        let b = bytes[i];
        if b == b'%' {
            if i + 2 >= bytes.len() || !bytes[i + 1].is_ascii_hexdigit() || !bytes[i + 2].is_ascii_hexdigit() {
                return Err(format!("invalid percent-escape in {what}"));
            }
            i += 3;
            continue;
        }
        if b <= 0x1F || b == 0x7F || b == b' ' {
            return Err(format!("invalid control/space byte in {what}"));
        }
        i += 1;
    }
    Ok(())
}

/// Split a raw URL string into RFC 3986 components WITHOUT normalising or decoding.
///
/// Grammar (RFC 3986 Appendix B, applied positionally):
///   URI = scheme ":" hier-part [ "?" query ] [ "#" fragment ]
///   hier-part = "//" authority path-abempty / path-absolute / path-rootless / path-empty
///   authority = [ userinfo "@" ] host [ ":" port ]
fn split_url(input: &str) -> Result<UrlParts, String> {
    // No raw spaces or controls anywhere in a URI.
    // (Percent-escapes are validated per-component below; here we reject the obvious globals
    //  that no component may contain.)
    let mut rest = input;

    // 1. fragment (everything after the FIRST '#')
    let fragment = match rest.find('#') {
        Some(pos) => {
            let frag = rest[pos + 1..].to_string();
            rest = &rest[..pos];
            Some(frag)
        }
        None => None,
    };

    // 2. query (everything after the FIRST '?')
    let query = match rest.find('?') {
        Some(pos) => {
            let q = rest[pos + 1..].to_string();
            rest = &rest[..pos];
            Some(q)
        }
        None => None,
    };

    // 3. scheme: ALPHA *( ALPHA / DIGIT / "+" / "-" / "." ) ":" — only if the ':' precedes
    //    the first '/', '?' or '#'. The scheme must start with a letter. A bare "foo:bar" is
    //    absolute; "/a:b" or "a/b:c" is a relative reference whose path happens to contain ':'.
    let mut scheme = String::new();
    if let Some(colon) = rest.find(':') {
        let candidate = &rest[..colon];
        let valid_scheme = !candidate.is_empty()
            && candidate.as_bytes()[0].is_ascii_alphabetic()
            && candidate
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b == b'+' || b == b'-' || b == b'.');
        // Ensure no '/' appears before the colon (otherwise the ':' is inside a path segment).
        let no_slash_before = !candidate.contains('/');
        if valid_scheme && no_slash_before {
            scheme = candidate.to_ascii_lowercase();
            rest = &rest[colon + 1..];
        }
    }

    // 4. authority: present iff what's left starts with "//".
    let mut userinfo = None;
    let mut host = String::new();
    let mut port = None;
    let mut has_authority = false;
    let after_authority;
    if let Some(stripped) = rest.strip_prefix("//") {
        has_authority = true;
        // authority ends at the first '/', and there is no '?'/'#' left (already stripped).
        let (authority, path_part) = match stripped.find('/') {
            Some(pos) => (&stripped[..pos], &stripped[pos..]),
            None => (stripped, ""),
        };
        after_authority = path_part.to_string();

        // userinfo: everything before the LAST '@' in the authority (RFC: userinfo may itself
        // contain ':' but not '@'; the host is what follows the final '@').
        let host_port = match authority.rfind('@') {
            Some(at) => {
                userinfo = Some(authority[..at].to_string());
                &authority[at + 1..]
            }
            None => authority,
        };

        // host + optional port. An IPv6 literal is bracketed "[...]"; the port colon is the one
        // AFTER the closing ']'. For a reg-name/IPv4 the port colon is the last ':'.
        if let Some(rest_hp) = host_port.strip_prefix('[') {
            // IPv6 / IPvFuture literal.
            match rest_hp.find(']') {
                Some(close) => {
                    host = format!("[{}]", &rest_hp[..close]);
                    let tail = &rest_hp[close + 1..];
                    if let Some(p) = tail.strip_prefix(':') {
                        port = Some(parse_port(p)?);
                    } else if !tail.is_empty() {
                        return Err("invalid characters after IPv6 host".to_string());
                    }
                }
                None => return Err("unterminated IPv6 host".to_string()),
            }
        } else {
            match host_port.rfind(':') {
                Some(colon) => {
                    host = host_port[..colon].to_string();
                    port = Some(parse_port(&host_port[colon + 1..])?);
                }
                None => host = host_port.to_string(),
            }
        }

        if let Some(ui) = &userinfo {
            validate_component(ui, "userinfo")?;
        }
        validate_component(&host, "host")?;
    } else {
        after_authority = rest.to_string();
    }

    let path = after_authority;
    validate_component(&path, "path")?;
    if let Some(q) = &query {
        validate_component(q, "query")?;
    }
    if let Some(f) = &fragment {
        validate_component(f, "fragment")?;
    }

    Ok(UrlParts {
        scheme,
        userinfo,
        host,
        port,
        path,
        query,
        fragment,
        has_authority,
    })
}

fn parse_port(s: &str) -> Result<i32, String> {
    if s.is_empty() {
        // An empty port ("host:") — treat as absent rather than error? RFC allows empty port.
        // To keep round-trip fidelity simple we reject it; "host:" is rare and ambiguous.
        return Err("empty port".to_string());
    }
    if !s.bytes().all(|b| b.is_ascii_digit()) {
        return Err(format!("port is not numeric: '{s}'"));
    }
    s.parse::<i32>().map_err(|_| format!("port out of range: '{s}'"))
}

/// Parse a URL string. Declared `=> Url | Error`, so (PERFORMANCE.md § Runtime-built records) the call passes `Url`'s descriptors
/// and the result is a boxed sealed `Url` (scheme/userinfo/host/port/path/query/fragment), or the
/// canonical `{ "type":"error", "message": ... }` value on a syntax violation.
#[no_mangle]
pub unsafe extern "C-unwind" fn lin_url_parse(s: *const u8, named_desc: *const u8, heap_desc: *const u8) -> *mut u8 {
    let input = match resolve_lin_str(s) {
        Some(v) => v,
        None => return make_error_tagged("invalid URL string"),
    };

    let parts = match split_url(&input) {
        Ok(p) => p,
        Err(e) => return make_error_tagged(&format!("invalid URL: {e}")),
    };

    use crate::sealed::fv;
    let fields = [
        ("scheme", fv::str(&parts.scheme)),
        ("userinfo", fv::opt_str(parts.userinfo.as_deref())),
        // host is always a String (possibly ""), but when there is no authority it must be "".
        ("host", fv::str(if parts.has_authority { &parts.host } else { "" })),
        ("port", parts.port.map_or(fv::null(), |p| fv::int32(p as i32))),
        ("path", fv::str(&parts.path)),
        ("query", fv::opt_str(parts.query.as_deref())),
        ("fragment", fv::opt_str(parts.fragment.as_deref())),
    ];
    crate::sealed::boxed_record_from_fields(&fields, named_desc, heap_desc)
}

/// Resolve `ref` against `base` using RFC 3986 §5 reference resolution (the `url` crate's
/// WHATWG implementation). Returns the resolved absolute URL string, or "" on error — the Lin
/// wrapper turns "" into an `Error`. `base` must be an absolute URL.
#[no_mangle]
pub unsafe extern "C-unwind" fn lin_url_join(base: *const u8, reference: *const u8) -> *mut LinString {
    let empty = || lin_string_from_bytes("".as_ptr(), 0);
    let base_s = match resolve_lin_str(base) {
        Some(v) => v,
        None => return empty(),
    };
    let ref_s = match resolve_lin_str(reference) {
        Some(v) => v,
        None => return empty(),
    };

    let base_url = match url::Url::parse(&base_s) {
        Ok(u) => u,
        Err(_) => return empty(),
    };
    match base_url.join(&ref_s) {
        Ok(resolved) => lin_string_from_bytes(resolved.as_str().as_ptr(), resolved.as_str().len() as u32),
        Err(_) => empty(),
    }
}
