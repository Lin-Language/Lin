use crate::string::{LinString, lin_string_from_bytes, lin_string_release};

use crate::map::{LinMap, lin_map_alloc, lin_map_set};
use crate::array::{lin_array_alloc, LinArray, lin_array_length, lin_array_get_tagged,
                   lin_flat_array_alloc_u8, lin_flat_array_push_u8};
use crate::tagged::{TaggedVal, TAG_STR, TAG_MAP, TAG_ARRAY, alloc_tagged, lin_unbox_ptr};

pub unsafe fn make_string(s: &str) -> *mut LinString {
    lin_string_from_bytes(s.as_ptr(), s.len() as u32)
}

pub unsafe fn make_error_tagged(msg: &str) -> *mut u8 {
    make_error_map(msg)
}

/// C-callable wrapper: take a LinString* message, return TaggedVal*(Map error).
#[no_mangle]
pub unsafe extern "C" fn lin_make_error_tagged(msg: *const LinString) -> *mut u8 {
    let slice = std::slice::from_raw_parts((*msg).data.as_ptr(), (*msg).len as usize);
    let s = std::str::from_utf8_unchecked(slice);
    make_error_tagged(s)
}

/// Build a `{ "type": "error", "message": <msg> }` LinMap box (TAG_MAP). Leg-2 canonical form
/// so `is Error` (TAG_MAP + has "type"+"message") works via the Leg-1 infra without reconstruction.
unsafe fn make_error_map(msg: &str) -> *mut u8 {
    let map = map_set_str(map_set_str(lin_map_alloc(4, 0), "type", "error"), "message", msg);
    alloc_tagged(TAG_MAP, map as u64)
}

/// Build a `fromJson` decode error as an owned `TaggedVal*(Map)` (ADR-031). Shape:
/// `{ "type": "error", "message": <msg>, "path": <path> }`. Returns TAG_MAP.
pub unsafe fn make_decode_error(msg: &str, path: &str) -> *mut u8 {
    let map = map_set_str(map_set_str(map_set_str(lin_map_alloc(4, 0), "type", "error"), "message", msg), "path", path);
    alloc_tagged(TAG_MAP, map as u64)
}

/// Set a string-valued field on a LinMap; returns the map. The local +1 on both key and value
/// strings created by `make_string` is released after `lin_map_set` retains its own references.
unsafe fn map_set_str(map: *mut LinMap, key: &str, val: &str) -> *mut LinMap {
    let k = make_string(key);
    let v = make_string(val);
    let mut tv: TaggedVal = std::mem::zeroed();
    tv.tag = TAG_STR;
    tv.payload = v as u64;
    lin_map_set(map, k, &tv);
    lin_string_release(k);
    lin_string_release(v);
    map
}

/// Resolve a path that may be either a bare LinString* or a TaggedVal*(Str).
/// Returns a Rust String on success, None on null/invalid input.
///
/// Discriminating boxed-vs-raw by the first byte is unsound: a boxed `TaggedVal{tag,pad,..}`
/// has `tag` at offset 0, but a raw `LinString{refcount:u32,len:u32,..}` has its refcount
/// there — so a string whose refcount's low byte equals TAG_STR(6) would be mis-detected as
/// boxed and its char data read as a pointer. Compare the FULL first 8 bytes instead: a
/// boxed string's leading u64 is exactly TAG_STR (tag=6 with zeroed pad), whereas a raw
/// LinString's leading u64 is `(len << 32) | refcount`, which only equals 6 for an empty
/// string with refcount exactly 6 — a collision narrow enough not to arise in practice.
pub unsafe fn resolve_lin_str(ptr: *const u8) -> Option<String> {
    if ptr.is_null() {
        return None;
    }
    let head = (ptr as *const u64).read_unaligned();
    let lin_str = if head == TAG_STR as u64 {
        lin_unbox_ptr(ptr) as *const LinString
    } else {
        ptr as *const LinString
    };
    let slice = std::slice::from_raw_parts((*lin_str).data.as_ptr(), (*lin_str).len as usize);
    std::str::from_utf8(slice).ok().map(|s| s.to_owned())
}

/// Read entire file as string. Returns TaggedVal*(Str) or TaggedVal*(Object error) on failure.
#[no_mangle]
pub unsafe extern "C" fn lin_fs_read_file(path: *const u8) -> *mut u8 {
    let path_str = match resolve_lin_str(path) {
        Some(s) => s,
        None => return make_error_tagged("invalid UTF-8 path"),
    };
    match std::fs::read_to_string(&path_str) {
        Ok(content) => alloc_tagged(TAG_STR, make_string(&content) as u64),
        Err(e) => make_error_tagged(&e.to_string()),
    }
}

/// Write string content to file. Returns null on success, error object on failure.
#[no_mangle]
pub unsafe extern "C" fn lin_fs_write_file(path: *const u8, content: *const u8) -> *mut u8 {
    let path_str = match resolve_lin_str(path) {
        Some(s) => s,
        None => return make_error_tagged("invalid path"),
    };
    let content_str = match resolve_lin_str(content) {
        Some(s) => s,
        None => return make_error_tagged("invalid content"),
    };
    match std::fs::write(&path_str, content_str.as_bytes()) {
        Ok(_) => std::ptr::null_mut(),
        Err(e) => make_error_tagged(&e.to_string()),
    }
}

/// Append string content to file. Returns null on success, error object on failure.
#[no_mangle]
pub unsafe extern "C" fn lin_fs_append_file(path: *const u8, content: *const u8) -> *mut u8 {
    use std::io::Write;
    let path_str = match resolve_lin_str(path) {
        Some(s) => s,
        None => return make_error_tagged("invalid path"),
    };
    let content_str = match resolve_lin_str(content) {
        Some(s) => s,
        None => return make_error_tagged("invalid content"),
    };
    let mut file = match std::fs::OpenOptions::new().create(true).append(true).open(&path_str) {
        Ok(f) => f,
        Err(e) => return make_error_tagged(&e.to_string()),
    };
    match file.write_all(content_str.as_bytes()) {
        Ok(_) => std::ptr::null_mut(),
        Err(e) => make_error_tagged(&e.to_string()),
    }
}

/// Check if file exists. Returns u8 bool.
#[no_mangle]
pub unsafe extern "C" fn lin_fs_exists(path: *const u8) -> u8 {
    let path_str = match resolve_lin_str(path) {
        Some(s) => s,
        None => return 0,
    };
    std::path::Path::new(&path_str).exists() as u8
}

/// Check if path is a regular file. Returns u8 bool.
#[no_mangle]
pub unsafe extern "C" fn lin_fs_is_file(path: *const u8) -> u8 {
    let path_str = match resolve_lin_str(path) {
        Some(s) => s,
        None => return 0,
    };
    std::path::Path::new(&path_str).is_file() as u8
}

/// Check if path is a directory. Returns u8 bool.
#[no_mangle]
pub unsafe extern "C" fn lin_fs_is_dir(path: *const u8) -> u8 {
    let path_str = match resolve_lin_str(path) {
        Some(s) => s,
        None => return 0,
    };
    std::path::Path::new(&path_str).is_dir() as u8
}

/// Set an Int64 field on a LinMap; returns the map.
unsafe fn map_set_int64(map: *mut LinMap, key: &str, val: i64) -> *mut LinMap {
    let k = make_string(key);
    let tv = TaggedVal { tag: crate::tagged::TAG_INT64, _pad: [0;7], payload: val as u64 };
    lin_map_set(map, k, &tv);
    lin_string_release(k);
    map
}

/// Set an Int32 field on a LinMap; returns the map.
unsafe fn map_set_int32(map: *mut LinMap, key: &str, val: i32) -> *mut LinMap {
    let k = make_string(key);
    let tv = TaggedVal { tag: crate::tagged::TAG_INT32, _pad: [0;7], payload: val as i64 as u64 };
    lin_map_set(map, k, &tv);
    lin_string_release(k);
    map
}

/// Set a Bool field on a LinMap; returns the map.
unsafe fn map_set_bool(map: *mut LinMap, key: &str, val: bool) -> *mut LinMap {
    let k = make_string(key);
    let tv = TaggedVal { tag: crate::tagged::TAG_BOOL, _pad: [0;7], payload: val as u64 };
    lin_map_set(map, k, &tv);
    lin_string_release(k);
    map
}

/// Build a +1 FileStat LinMap from a std::fs::Metadata.
unsafe fn filestat_map(meta: &std::fs::Metadata, is_symlink: bool) -> *mut LinMap {
    use std::time::UNIX_EPOCH;
    let modified = meta.modified().ok()
        .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
        .map(|d| d.as_millis() as i64)
        .unwrap_or(0);
    let created = meta.created().ok()
        .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
        .map(|d| d.as_millis() as i64)
        .unwrap_or(0);
    let size = meta.len() as i64;
    let is_file = meta.is_file();
    let is_dir = meta.is_dir();

    #[cfg(unix)]
    let mode: i32 = { use std::os::unix::fs::MetadataExt; meta.mode() as i32 };
    #[cfg(not(unix))]
    let mode: i32 = 0i32;

    let map = lin_map_alloc(8, 0);
    map_set_int64(map, "size", size);
    map_set_int64(map, "modified", modified);
    map_set_int64(map, "created", created);
    map_set_bool(map, "isFile", is_file);
    map_set_bool(map, "isDir", is_dir);
    map_set_bool(map, "isSymlink", is_symlink);
    map_set_int32(map, "mode", mode);
    map
}

/// A `FileStat | Error` success value (ADR-139): the sealed `FileStat` in the caller's layout,
/// boxed as `TaggedVal(TAG_RECORD)` (the box takes the struct's only reference).
unsafe fn make_filestat(
    meta: &std::fs::Metadata,
    is_symlink: bool,
    named_desc: *const u8,
    heap_desc: *const u8,
) -> *mut u8 {
    let map = filestat_map(meta, is_symlink);
    let rec = crate::sealed::record_from_runtime_map(map, named_desc, heap_desc);
    alloc_tagged(crate::tagged::TAG_RECORD, rec as u64)
}

/// File metadata, following symlinks (reports the target). Declared `=> FileStat | Error`, so
/// (ADR-139) the call passes `FileStat`'s descriptors: on success the result is a boxed sealed
/// `FileStat` (isSymlink always false here), on failure the error object.
#[no_mangle]
pub unsafe extern "C" fn lin_fs_stat(path: *const u8, named_desc: *const u8, heap_desc: *const u8) -> *mut u8 {
    let path_str = match resolve_lin_str(path) {
        Some(s) => s,
        None => return make_error_tagged("invalid path"),
    };
    match std::fs::metadata(&path_str) {
        Err(e) => make_error_tagged(&e.to_string()),
        // A following stat resolved the link, so the result describes the target: isSymlink=false.
        Ok(meta) => make_filestat(&meta, false, named_desc, heap_desc),
    }
}

/// Like `stat`, but does NOT follow a final symlink: reports metadata about the link itself
/// (isSymlink=true when `path` is a symbolic link). Same ABI as `lin_fs_stat`.
#[no_mangle]
pub unsafe extern "C" fn lin_fs_lstat(path: *const u8, named_desc: *const u8, heap_desc: *const u8) -> *mut u8 {
    let path_str = match resolve_lin_str(path) {
        Some(s) => s,
        None => return make_error_tagged("invalid path"),
    };
    match std::fs::symlink_metadata(&path_str) {
        Err(e) => make_error_tagged(&e.to_string()),
        Ok(meta) => {
            let is_symlink = meta.file_type().is_symlink();
            make_filestat(&meta, is_symlink, named_desc, heap_desc)
        }
    }
}

/// List directory entries. Returns TaggedVal*(Array of Str) on success, TaggedVal*(Object error) on failure.
#[no_mangle]
pub unsafe extern "C" fn lin_fs_list_dir(path: *const u8) -> *mut u8 {
    let path_str = match resolve_lin_str(path) {
        Some(s) => s,
        None => return make_error_tagged("invalid UTF-8 path"),
    };
    match std::fs::read_dir(&path_str) {
        Err(e) => make_error_tagged(&e.to_string()),
        Ok(entries) => {
            let arr = lin_array_alloc(8);
            for entry in entries.flatten() {
                let name = entry.file_name().to_string_lossy().to_string();
                let s = make_string(&name);
                let mut tv: crate::tagged::TaggedVal = std::mem::zeroed();
                tv.tag = TAG_STR;
                tv.payload = s as u64;
                crate::array::lin_array_push_tagged(arr, &tv as *const crate::tagged::TaggedVal as *const u8);
            }
            alloc_tagged(TAG_ARRAY, arr as u64)
        }
    }
}

/// Create a single directory. Returns null on success, TaggedVal*(Object error) on failure.
#[no_mangle]
pub unsafe extern "C" fn lin_fs_mkdir(path: *const u8) -> *mut u8 {
    let path_str = match resolve_lin_str(path) {
        Some(s) => s,
        None => return make_error_tagged("invalid UTF-8 path"),
    };
    match std::fs::create_dir(&path_str) {
        Ok(_) => std::ptr::null_mut(),
        Err(e) => make_error_tagged(&e.to_string()),
    }
}

/// Create a directory and all parent directories. Returns null on success, TaggedVal*(Object error) on failure.
#[no_mangle]
pub unsafe extern "C" fn lin_fs_mkdir_all(path: *const u8) -> *mut u8 {
    let path_str = match resolve_lin_str(path) {
        Some(s) => s,
        None => return make_error_tagged("invalid UTF-8 path"),
    };
    match std::fs::create_dir_all(&path_str) {
        Ok(_) => std::ptr::null_mut(),
        Err(e) => make_error_tagged(&e.to_string()),
    }
}

/// Delete a file. Returns null on success, TaggedVal*(Object error) on failure.
#[no_mangle]
pub unsafe extern "C" fn lin_fs_delete_file(path: *const u8) -> *mut u8 {
    let path_str = match resolve_lin_str(path) {
        Some(s) => s,
        None => return make_error_tagged("invalid UTF-8 path"),
    };
    match std::fs::remove_file(&path_str) {
        Ok(_) => std::ptr::null_mut(),
        Err(e) => make_error_tagged(&e.to_string()),
    }
}

/// Rename (move) a file or directory. Returns null on success, TaggedVal*(Object error) on failure.
#[no_mangle]
pub unsafe extern "C" fn lin_fs_rename(from: *const u8, to: *const u8) -> *mut u8 {
    let from_str = match resolve_lin_str(from) {
        Some(s) => s,
        None => return make_error_tagged("invalid UTF-8 source path"),
    };
    let to_str = match resolve_lin_str(to) {
        Some(s) => s,
        None => return make_error_tagged("invalid UTF-8 destination path"),
    };
    match std::fs::rename(&from_str, &to_str) {
        Ok(_) => std::ptr::null_mut(),
        Err(e) => make_error_tagged(&e.to_string()),
    }
}

/// Read lines from file. Returns TaggedVal*(Array of Str) on success, TaggedVal*(Object error) on failure.
#[no_mangle]
pub unsafe extern "C" fn lin_fs_read_lines(path: *const u8) -> *mut u8 {
    let path_str = match resolve_lin_str(path) {
        Some(s) => s,
        None => return make_error_tagged("invalid UTF-8 path"),
    };
    let content = match std::fs::read_to_string(&path_str) {
        Ok(s) => s,
        Err(e) => return make_error_tagged(&e.to_string()),
    };
    let lines: Vec<&str> = content.lines().collect();
    let arr = lin_array_alloc(lines.len().max(4) as u64);
    for line in &lines {
        let s = make_string(line);
        let mut tv: TaggedVal = std::mem::zeroed();
        tv.tag = TAG_STR;
        tv.payload = s as u64;
        crate::array::lin_array_push_tagged(arr, &tv as *const TaggedVal as *const u8);
    }
    alloc_tagged(TAG_ARRAY, arr as u64)
}

/// Copy a file from src to dst. Returns null on success, TaggedVal*(Object error) on failure.
#[no_mangle]
pub unsafe extern "C" fn lin_fs_cp(src: *const u8, dst: *const u8) -> *mut u8 {
    let src_str = match resolve_lin_str(src) {
        Some(s) => s,
        None => return make_error_tagged("invalid UTF-8 source path"),
    };
    let dst_str = match resolve_lin_str(dst) {
        Some(s) => s,
        None => return make_error_tagged("invalid UTF-8 destination path"),
    };
    match std::fs::copy(&src_str, &dst_str) {
        Ok(_) => std::ptr::null_mut(),
        Err(e) => make_error_tagged(&e.to_string()),
    }
}

/// Remove a file or directory. recursive!=0 allows removing directories recursively.
/// Returns null on success, TaggedVal*(Object error) on failure.
#[no_mangle]
pub unsafe extern "C" fn lin_fs_rm(path: *const u8, recursive: i32) -> *mut u8 {
    let path_str = match resolve_lin_str(path) {
        Some(s) => s,
        None => return make_error_tagged("invalid UTF-8 path"),
    };
    let p = std::path::Path::new(&path_str);
    let result = if recursive != 0 {
        if p.is_dir() {
            std::fs::remove_dir_all(p)
        } else {
            std::fs::remove_file(p)
        }
    } else {
        std::fs::remove_file(p)
    };
    match result {
        Ok(_) => std::ptr::null_mut(),
        Err(e) => make_error_tagged(&e.to_string()),
    }
}

/// List all files recursively under path. Returns TaggedVal*(Array of Str) on success, error on failure.
/// Paths are relative to the given root directory.
#[no_mangle]
pub unsafe extern "C" fn lin_fs_list_dir_all(path: *const u8) -> *mut u8 {
    let path_str = match resolve_lin_str(path) {
        Some(s) => s,
        None => return make_error_tagged("invalid UTF-8 path"),
    };
    let arr = lin_array_alloc(8);
    match collect_dir_recursive(&path_str, "", arr) {
        Ok(_) => alloc_tagged(TAG_ARRAY, arr as u64),
        Err(e) => {
            // arr will leak but this is an error path
            make_error_tagged(&e)
        }
    }
}

unsafe fn collect_dir_recursive(base: &str, prefix: &str, arr: *mut LinArray) -> Result<(), String> {
    let read_path = if prefix.is_empty() {
        base.to_string()
    } else {
        format!("{}/{}", base, prefix)
    };
    let entries = std::fs::read_dir(&read_path)
        .map_err(|e| e.to_string())?;
    for entry in entries.flatten() {
        let name = entry.file_name().to_string_lossy().to_string();
        let rel = if prefix.is_empty() {
            name.clone()
        } else {
            format!("{}/{}", prefix, name)
        };
        let s = make_string(&rel);
        let mut tv: TaggedVal = std::mem::zeroed();
        tv.tag = TAG_STR;
        tv.payload = s as u64;
        crate::array::lin_array_push_tagged(arr, &tv as *const TaggedVal as *const u8);
        let ft = entry.file_type().map_err(|e| e.to_string())?;
        if ft.is_dir() {
            collect_dir_recursive(base, &rel, arr)?;
        }
    }
    Ok(())
}

/// Read a file as raw bytes. Returns TaggedVal*(flat UInt8 array) on success, error on failure.
/// The result is a packed UInt8[] byte buffer (§27.1): one byte per element.
#[no_mangle]
pub unsafe extern "C" fn lin_fs_read_file_bytes(path: *const u8) -> *mut u8 {
    let path_str = match resolve_lin_str(path) {
        Some(s) => s,
        None => return make_error_tagged("invalid UTF-8 path"),
    };
    let bytes = match std::fs::read(&path_str) {
        Ok(b) => b,
        Err(e) => return make_error_tagged(&e.to_string()),
    };
    let arr = lin_flat_array_alloc_u8(bytes.len().max(4) as u64);
    for b in &bytes {
        lin_flat_array_push_u8(arr, *b);
    }
    alloc_tagged(TAG_ARRAY, arr as u64)
}

/// Write a UInt8[] byte buffer as raw bytes to a file.
/// arr is a TaggedVal*(Array) or raw LinArray*; the inner array is normally a
/// flat UInt8 array (read directly from its u8 data) but a tagged array is also
/// tolerated (each element read via lin_array_get_tagged).
/// Returns null on success, error on failure.
#[no_mangle]
pub unsafe extern "C" fn lin_fs_write_file_bytes(path: *const u8, arr: *const u8) -> *mut u8 {
    let path_str = match resolve_lin_str(path) {
        Some(s) => s,
        None => return make_error_tagged("invalid UTF-8 path"),
    };
    if arr.is_null() {
        return make_error_tagged("null array");
    }
    // arr may be a TaggedVal*(Array) or a raw LinArray*
    let tag = *arr;
    let lin_arr = if tag == TAG_ARRAY {
        let tv = arr as *const TaggedVal;
        (*tv).payload as *const LinArray
    } else {
        arr as *const LinArray
    };
    let len = lin_array_length(lin_arr) as usize;
    let mut bytes: Vec<u8> = Vec::with_capacity(len);
    let elem_tag = (*lin_arr).elem_tag;
    if elem_tag == crate::tagged::TAG_UINT8 || elem_tag == crate::tagged::TAG_INT8 {
        // Flat 1-byte array: read raw bytes straight from the data buffer.
        let data = (*lin_arr).data as *const u8;
        for i in 0..len {
            bytes.push(*data.add(i));
        }
    } else {
        // Fallback for tagged or other-width arrays: box each element and truncate.
        for i in 0..len as i64 {
            let tv_ptr = lin_array_get_tagged(lin_arr, i);
            let val = if tv_ptr.is_null() {
                0u8
            } else {
                let payload = (*tv_ptr).payload;
                let v = payload as i32;
                // Free the box returned by lin_array_get_tagged. It may be an immutable cached
                // small-int static (the flat-int arms route through the box cache), so use the
                // cached-box-safe release rather than a raw dealloc.
                crate::tagged::lin_tagged_release(tv_ptr as *mut u8);
                v as u8
            };
            bytes.push(val);
        }
    }
    match std::fs::write(&path_str, &bytes) {
        Ok(_) => std::ptr::null_mut(),
        Err(e) => make_error_tagged(&e.to_string()),
    }
}

/// Write an array of strings to a file, one per line with a trailing newline.
/// arr is a TaggedVal*(Array of Str).
/// Returns null on success, error on failure.
#[no_mangle]
pub unsafe extern "C" fn lin_fs_write_lines(path: *const u8, arr: *const u8) -> *mut u8 {
    let path_str = match resolve_lin_str(path) {
        Some(s) => s,
        None => return make_error_tagged("invalid UTF-8 path"),
    };
    if arr.is_null() {
        return make_error_tagged("null array");
    }
    // arr may be a TaggedVal*(Array) or a raw LinArray*
    let tag = *arr;
    let lin_arr = if tag == TAG_ARRAY {
        let tv = arr as *const TaggedVal;
        (*tv).payload as *const LinArray
    } else {
        arr as *const LinArray
    };
    let len = lin_array_length(lin_arr) as usize;
    let mut lines: Vec<String> = Vec::with_capacity(len);
    // Read each String element's LinString* directly from the array's data buffer
    // (payload field of the 16-byte LinArrayElem), the same way lin_string_join_arr
    // does. This avoids lin_array_get_tagged, which allocates a fresh TaggedVal and
    // retains the payload — the previous `resolve_lin_str(tv as *const u8)` approach
    // misread that wrapper as a LinString and leaked the retain, causing intermittent
    // wild-pointer reads under load.
    for i in 0..len {
        let elem = (*lin_arr).data.add(i);
        let s = (*elem).payload as *const crate::string::LinString;
        if s.is_null() {
            lines.push(String::new());
        } else {
            let slice = std::slice::from_raw_parts((*s).data.as_ptr(), (*s).len as usize);
            lines.push(std::str::from_utf8(slice).unwrap_or_default().to_owned());
        }
    }
    let content = lines.join("\n") + "\n";
    match std::fs::write(&path_str, content.as_bytes()) {
        Ok(_) => std::ptr::null_mut(),
        Err(e) => make_error_tagged(&e.to_string()),
    }
}

/// Expand a shell-glob `pattern` to every matching path, sorted, as a TaggedVal*(Array of Str).
/// No-match is an ordinary empty array (NOT an error); only a malformed pattern is an Error.
/// I/O errors during iteration skip the offending entry, matching shell tolerance.
#[no_mangle]
pub unsafe extern "C" fn lin_fs_glob(pattern: *const u8) -> *mut u8 {
    let pat = match resolve_lin_str(pattern) {
        Some(s) => s,
        None => return make_error_tagged("invalid UTF-8 pattern"),
    };
    let paths = match glob::glob(&pat) {
        Ok(p) => p,
        // A malformed pattern (e.g. an unterminated `[`-class) is the only Error outcome.
        Err(e) => return make_error_tagged(&e.to_string()),
    };
    let arr = lin_array_alloc(8);
    for entry in paths {
        // I/O errors mid-iteration skip the entry (shell tolerance); only collect matches.
        if let Ok(path) = entry {
            let name = path.to_string_lossy().to_string();
            let s = make_string(&name);
            let mut tv: TaggedVal = std::mem::zeroed();
            tv.tag = TAG_STR;
            tv.payload = s as u64;
            crate::array::lin_array_push_tagged(arr, &tv as *const TaggedVal as *const u8);
        }
    }
    alloc_tagged(TAG_ARRAY, arr as u64)
}

/// Create a unique, empty temp FILE with owner-only (0600) perms; return its absolute path as a
/// TaggedVal*(Str). `prefix`/`suffix` shape the generated name (empty string = default). The Lin
/// side owns the lifecycle: we `.keep()` the handle so the file outlives the Rust handle and is
/// NOT auto-deleted on drop (raw tempFile is caller-deletes; withTempFile cleans up in pure Lin).
#[no_mangle]
pub unsafe extern "C" fn lin_fs_temp_file(prefix: *const u8, suffix: *const u8) -> *mut u8 {
    let prefix_str = resolve_lin_str(prefix).unwrap_or_default();
    let suffix_str = resolve_lin_str(suffix).unwrap_or_default();
    let mut builder = tempfile::Builder::new();
    builder.prefix(&prefix_str).suffix(&suffix_str);
    let named = match builder.tempfile() {
        Ok(f) => f,
        Err(e) => return make_error_tagged(&e.to_string()),
    };
    // keep() consumes the handle WITHOUT deleting the file, handing the path to Lin.
    match named.keep() {
        Ok((_file, path)) => {
            let s = make_string(&path.to_string_lossy());
            alloc_tagged(TAG_STR, s as u64)
        }
        Err(e) => make_error_tagged(&e.to_string()),
    }
}

/// Create a unique temp DIRECTORY; return its absolute path as a TaggedVal*(Str). As with
/// tempFile, we `.keep()` the handle so the directory is NOT auto-deleted on drop — the Lin
/// side owns the lifecycle (caller deletes with `rm(dir, { recursive: true })`).
#[no_mangle]
pub unsafe extern "C" fn lin_fs_temp_dir() -> *mut u8 {
    let dir = match tempfile::TempDir::new() {
        Ok(d) => d,
        Err(e) => return make_error_tagged(&e.to_string()),
    };
    // keep() consumes the handle WITHOUT removing the directory.
    let path = dir.keep();
    let s = make_string(&path.to_string_lossy());
    alloc_tagged(TAG_STR, s as u64)
}

/// Set Unix permission bits of `path` to `mode`. Returns null on success, Error on failure.
/// On non-Unix this is a no-op returning null (consistent with `mode: 0` in stat there).
#[no_mangle]
pub unsafe extern "C" fn lin_fs_chmod(path: *const u8, mode: i32) -> *mut u8 {
    let path_str = match resolve_lin_str(path) {
        Some(s) => s,
        None => return make_error_tagged("invalid UTF-8 path"),
    };
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let perms = std::fs::Permissions::from_mode(mode as u32);
        match std::fs::set_permissions(&path_str, perms) {
            Ok(_) => std::ptr::null_mut(),
            Err(e) => make_error_tagged(&e.to_string()),
        }
    }
    #[cfg(not(unix))]
    {
        let _ = mode;
        std::ptr::null_mut()
    }
}

/// Create a symbolic link at `link_path` pointing at `target` (stored verbatim, may be relative
/// and need not exist). Returns null on success, Error if `link_path` already exists or on other
/// failure. On non-Unix returns an Error (symlinks need elevated/typed handling there).
#[no_mangle]
pub unsafe extern "C" fn lin_fs_symlink(target: *const u8, link_path: *const u8) -> *mut u8 {
    let target_str = match resolve_lin_str(target) {
        Some(s) => s,
        None => return make_error_tagged("invalid UTF-8 target path"),
    };
    let link_str = match resolve_lin_str(link_path) {
        Some(s) => s,
        None => return make_error_tagged("invalid UTF-8 link path"),
    };
    #[cfg(unix)]
    {
        match std::os::unix::fs::symlink(&target_str, &link_str) {
            Ok(_) => std::ptr::null_mut(),
            Err(e) => make_error_tagged(&e.to_string()),
        }
    }
    #[cfg(not(unix))]
    {
        let _ = (target_str, link_str);
        make_error_tagged("symlink is not supported on this platform")
    }
}

/// Read the target string stored in the symbolic link at `path` (verbatim, not resolved).
/// Returns a TaggedVal*(Str), or Error if `path` is not a symlink or does not exist.
#[no_mangle]
pub unsafe extern "C" fn lin_fs_readlink(path: *const u8) -> *mut u8 {
    let path_str = match resolve_lin_str(path) {
        Some(s) => s,
        None => return make_error_tagged("invalid UTF-8 path"),
    };
    match std::fs::read_link(&path_str) {
        Ok(target) => {
            let s = make_string(&target.to_string_lossy());
            alloc_tagged(TAG_STR, s as u64)
        }
        Err(e) => make_error_tagged(&e.to_string()),
    }
}

/// True if `path` exists and is itself a symbolic link (does NOT follow the link). Total: false
/// for regular files, directories, non-existent paths, or invalid input. Returns u8 bool.
#[no_mangle]
pub unsafe extern "C" fn lin_fs_is_symlink(path: *const u8) -> u8 {
    let path_str = match resolve_lin_str(path) {
        Some(s) => s,
        None => return 0,
    };
    match std::fs::symlink_metadata(&path_str) {
        Ok(meta) => meta.file_type().is_symlink() as u8,
        Err(_) => 0,
    }
}

/// Create `path` as an empty file if absent (no parent dirs created); otherwise bump its mtime
/// to now without changing contents. Returns null on success, Error if a parent dir is missing.
#[no_mangle]
pub unsafe extern "C" fn lin_fs_touch(path: *const u8) -> *mut u8 {
    let path_str = match resolve_lin_str(path) {
        Some(s) => s,
        None => return make_error_tagged("invalid UTF-8 path"),
    };
    // create(true) makes the file if absent; opening an existing file for write does not
    // truncate (no .truncate(true)), preserving contents. We then set mtime to now.
    match std::fs::OpenOptions::new().create(true).write(true).open(&path_str) {
        Ok(_) => {}
        Err(e) => return make_error_tagged(&e.to_string()),
    }
    // Bump mtime to "now" so an existing file is freshened (matches touch(1)).
    let now = std::time::SystemTime::now();
    let ftime = std::fs::FileTimes::new().set_modified(now).set_accessed(now);
    match std::fs::OpenOptions::new().write(true).open(&path_str)
        .and_then(|f| f.set_times(ftime))
    {
        Ok(_) => std::ptr::null_mut(),
        Err(e) => make_error_tagged(&e.to_string()),
    }
}

/// Resolve `path` to its canonical, absolute, symlink-free form by touching the filesystem.
/// Returns a TaggedVal*(Str), or Error if any component does not exist.
#[no_mangle]
pub unsafe extern "C" fn lin_fs_realpath(path: *const u8) -> *mut u8 {
    let path_str = match resolve_lin_str(path) {
        Some(s) => s,
        None => return make_error_tagged("invalid UTF-8 path"),
    };
    match std::fs::canonicalize(&path_str) {
        Ok(canon) => {
            let s = make_string(&canon.to_string_lossy());
            alloc_tagged(TAG_STR, s as u64)
        }
        Err(e) => make_error_tagged(&e.to_string()),
    }
}

#[cfg(test)]
mod write_lines_tests {
    use super::*;
    use crate::array::{lin_array_alloc, lin_array_push};
    use crate::string::lin_string_from_bytes;
    use crate::tagged::{alloc_tagged, TAG_STR, TAG_ARRAY};

    // Regression: lin_fs_write_lines previously read each String element with
    // resolve_lin_str(tv as *const u8) on a freshly lin_array_get_tagged'd TaggedVal,
    // which misread the wrapper and leaked a retain — producing intermittent wild-pointer
    // SEGVs under allocation load. This test drives write_lines directly with a real
    // tagged String[] and verifies the file contents, exercising the element-read path.
    // Run under `cargo test` (and the -Zsanitizer=address CI leg) it is deterministic.
    #[test]
    fn write_lines_reads_string_elements_correctly() {
        unsafe {
            // Build a tagged String[] = ["foo", "bar", "baz"].
            let arr = lin_array_alloc(4);
            for word in ["foo", "bar", "baz"] {
                let s = lin_string_from_bytes(word.as_ptr(), word.len() as u32);
                let payload = s as u64;
                lin_array_push(arr, &payload as *const u64 as *const u8, TAG_STR);
            }
            let arr_tagged = alloc_tagged(TAG_ARRAY, arr as u64);

            // Path string as a TaggedVal*(Str), matching how Lin passes a String arg.
            let path = "/tmp/lin_write_lines_unit_test.txt";
            let path_str = lin_string_from_bytes(path.as_ptr(), path.len() as u32);
            let path_tagged = alloc_tagged(TAG_STR, path_str as u64);

            let res = lin_fs_write_lines(path_tagged as *const u8, arr_tagged as *const u8);
            assert!(res.is_null(), "write_lines should succeed (null = ok)");

            let written = std::fs::read_to_string(path).expect("file should exist");
            assert_eq!(written, "foo\nbar\nbaz\n");
            let _ = std::fs::remove_file(path);
        }
    }
}
