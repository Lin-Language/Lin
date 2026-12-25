use crate::string::{LinString, lin_string_alloc, lin_string_from_bytes};
use std::ffi::{OsStr, OsString};
use std::path::Path;

/// The bytes of a part of a path that came from a `String`, so they are UTF-8.
unsafe fn part_string(part: &[u8]) -> *mut LinString {
    lin_string_from_bytes(part.as_ptr(), part.len())
}

unsafe fn os_part_string(part: Option<&OsStr>) -> *mut LinString {
    part_string(part.map_or(&[], OsStr::as_encoded_bytes))
}

/// One new string holding `parts` in order.
unsafe fn joined_string(parts: [&str; 3]) -> *mut LinString {
    let len: usize = parts.iter().map(|part| part.len()).sum();
    crate::string::checked_len(len);
    let result = lin_string_alloc(len);
    let mut at = (*result).data.as_mut_ptr();
    for part in parts {
        std::ptr::copy_nonoverlapping(part.as_ptr(), at, part.len());
        at = at.add(part.len());
    }
    result
}

#[no_mangle]
pub unsafe extern "C" fn lin_path_basename(p: *const LinString) -> *mut LinString {
    os_part_string(Path::new((*p).as_str()).file_name())
}

#[no_mangle]
pub unsafe extern "C" fn lin_path_dirname(p: *const LinString) -> *mut LinString {
    let parent = Path::new((*p).as_str()).parent().map_or(&[][..], |parent| parent.as_os_str().as_encoded_bytes());
    // Empty parent (e.g. "file.txt" has parent "") should be "."
    part_string(if parent.is_empty() { b"." } else { parent })
}

#[no_mangle]
pub unsafe extern "C" fn lin_path_extname(p: *const LinString) -> *mut LinString {
    match Path::new((*p).as_str()).extension() {
        // An extension is a slice of the path, just after its dot.
        Some(extension) => {
            let extension = extension.as_encoded_bytes();
            part_string(std::slice::from_raw_parts(extension.as_ptr().sub(1), extension.len() + 1))
        }
        None => part_string(b""),
    }
}

#[no_mangle]
pub unsafe extern "C" fn lin_path_stem(p: *const LinString) -> *mut LinString {
    os_part_string(Path::new((*p).as_str()).file_stem())
}

#[no_mangle]
pub unsafe extern "C" fn lin_path_is_absolute(p: *const LinString) -> bool {
    let st = (*p).as_str();
    Path::new(st).is_absolute()
}

/// Resolve . and .. components without touching the filesystem.
#[no_mangle]
pub unsafe extern "C" fn lin_path_normalize(p: *const LinString) -> *mut LinString {
    let st = (*p).as_str();
    let is_absolute = st.starts_with('/');
    let mut components: Vec<&str> = Vec::new();
    for part in st.split('/') {
        match part {
            "" | "." => {}
            ".." => {
                components.pop();
            }
            other => components.push(other),
        }
    }
    if !is_absolute && components.is_empty() {
        return part_string(b".");
    }
    let mut result = String::with_capacity(st.len() + 1);
    for (i, component) in components.iter().enumerate() {
        if i > 0 || is_absolute {
            result.push('/');
        }
        result.push_str(component);
    }
    if result.is_empty() {
        result.push('/');
    }
    part_string(result.as_bytes())
}

/// Join two path segments, normalising redundant slashes.
#[no_mangle]
pub unsafe extern "C-unwind" fn lin_path_join2(a: *const LinString, b: *const LinString) -> *mut LinString {
    let a_str = (*a).as_str();
    let b_str = (*b).as_str();
    joined_string(if a_str.is_empty() {
        [b_str, "", ""]
    } else if b_str.is_empty() {
        [a_str, "", ""]
    } else if a_str.ends_with('/') || b_str.starts_with('/') {
        [a_str.trim_end_matches('/'), b_str, ""]
    } else {
        [a_str, "/", b_str]
    })
}

fn into_text(text: OsString) -> String {
    text.into_string().unwrap_or_else(|text| text.to_string_lossy().into_owned())
}

/// Resolve a path to an absolute path using the real filesystem (canonicalise if possible,
/// otherwise join cwd + path).
#[no_mangle]
pub unsafe extern "C-unwind" fn lin_path_resolve(p: *const LinString) -> *mut LinString {
    let st = (*p).as_str();
    let result = std::fs::canonicalize(st).map(|p| into_text(p.into_os_string())).unwrap_or_else(|_| {
        let cwd = std::env::current_dir().map(|p| into_text(p.into_os_string())).unwrap_or_default();
        if Path::new(st).is_absolute() {
            st.to_string()
        } else {
            format!("{}/{}", cwd, st)
        }
    });
    part_string(result.as_bytes())
}
