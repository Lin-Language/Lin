use crate::string::{LinString, lin_string_from_bytes, lin_string_release};
use crate::map::{lin_map_alloc, map_store};
use crate::tagged::{TaggedVal, TAG_STR, alloc_tagged};

unsafe fn make_lin_string(s: &str) -> *mut LinString {
    lin_string_from_bytes(s.as_ptr(), s.len())
}

/// Get an environment variable by name.
/// Returns a TaggedVal*(Str) if the variable is set, or null pointer if not found.
#[no_mangle]
pub unsafe extern "C" fn lin_env_get(name: *const LinString) -> *mut u8 {
    let slice = std::slice::from_raw_parts((*name).data.as_ptr(), (*name).len as usize);
    let st = match std::str::from_utf8(slice) {
        Ok(s) => s,
        Err(_) => return std::ptr::null_mut(),
    };
    match std::env::var(st) {
        Ok(val) => {
            let s = make_lin_string(&val);
            alloc_tagged(TAG_STR, s as u64)
        }
        Err(_) => std::ptr::null_mut(),
    }
}

/// Set an environment variable.
/// Returns null.
#[no_mangle]
pub unsafe extern "C" fn lin_env_set(name: *const LinString, value: *const LinString) {
    let name_slice = std::slice::from_raw_parts((*name).data.as_ptr(), (*name).len as usize);
    let val_slice = std::slice::from_raw_parts((*value).data.as_ptr(), (*value).len as usize);
    if let (Ok(n), Ok(v)) = (std::str::from_utf8(name_slice), std::str::from_utf8(val_slice)) {
        std::env::set_var(n, v);
    }
}

/// Unset (remove) an environment variable.
/// Returns null.
#[no_mangle]
pub unsafe extern "C" fn lin_env_unset(name: *const LinString) {
    let slice = std::slice::from_raw_parts((*name).data.as_ptr(), (*name).len as usize);
    if let Ok(st) = std::str::from_utf8(slice) {
        std::env::remove_var(st);
    }
}

/// Return the environment variables as a raw `LinMap*` (+1; key→string value), the representation of
/// the typed `{ String: String }` return std/env declares (no box, no decode). A variable whose name
/// or value is not UTF-8 is left out.
#[no_mangle]
pub unsafe extern "C" fn lin_env_environ() -> *mut u8 {
    let vars: Vec<(String, String)> = std::env::vars_os()
        .filter_map(|(name, value)| Some((name.into_string().ok()?, value.into_string().ok()?)))
        .collect();
    let cap = (vars.len().max(4)) as u32;
    let map = lin_map_alloc(cap, 0);
    for (key, val) in &vars {
        let k = make_lin_string(key);
        let v = make_lin_string(val);
        let mut tv: TaggedVal = std::mem::zeroed();
        tv.tag = TAG_STR;
        tv.payload = v as u64;
        map_store(map, k, &tv);
        lin_string_release(k);
        lin_string_release(v);
    }
    map as *mut u8
}
