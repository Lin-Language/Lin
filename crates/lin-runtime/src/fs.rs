use std::ffi::{OsStr, OsString};
use std::fs::File;
use std::io::{BufRead, BufReader, BufWriter, Read, Write};
use std::path::{Path, PathBuf};

use crate::string::{LinString, lin_string_from_bytes, lin_string_release, string_alloc_uninit, string_len};

use crate::map::{LinMap, lin_map_alloc, map_store};
use crate::array::{lin_array_alloc, lin_array_release, LinArray, lin_array_length, lin_array_get_tagged,
                   lin_flat_array_alloc_u8, lin_flat_array_push_u8};
use crate::tagged::{TaggedVal, TAG_STR, TAG_MAP, TAG_ARRAY, alloc_tagged, lin_unbox_ptr};

pub unsafe fn make_string(s: &str) -> *mut LinString {
    lin_string_from_bytes(s.as_ptr(), s.len())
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

/// Build a `fromJson` decode error as an owned `TaggedVal*(Map)` (ADR-028). Shape:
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
    map_store(map, k, &tv);
    lin_string_release(k);
    lin_string_release(v);
    map
}

/// Resolve a path that may be either a bare LinString* or a TaggedVal*(Str).
/// Returns a Rust String on success, None on null/invalid input.
pub unsafe fn resolve_lin_str(ptr: *const u8) -> Option<String> {
    borrow_lin_str(ptr).map(str::to_owned)
}

/// `resolve_lin_str` without the copy; the borrow lasts as long as the caller's string.
pub unsafe fn borrow_lin_str<'a>(ptr: *const u8) -> Option<&'a str> {
    let lin_str = lin_str_of(ptr)?;
    let slice = std::slice::from_raw_parts((*lin_str).data.as_ptr(), (*lin_str).len as usize);
    std::str::from_utf8(slice).ok()
}

/// The string `ptr` is, or boxes.
unsafe fn lin_str_of(ptr: *const u8) -> Option<*const LinString> {
    if ptr.is_null() {
        return None;
    }
    Some(if crate::tagged::is_boxed_str(ptr) {
        lin_unbox_ptr(ptr) as *const LinString
    } else {
        ptr as *const LinString
    })
}

/// `borrow_lin_str` for text that may be long: a string already known to be ASCII is not read
/// again to be checked.
unsafe fn borrow_content<'a>(ptr: *const u8) -> Option<&'a str> {
    let lin_str = lin_str_of(ptr)?;
    if LinString::ascii_known(lin_str, (*lin_str).len as usize) == Some(true) {
        return Some((*lin_str).as_str());
    }
    borrow_lin_str(ptr)
}

/// Read entire file as string. Returns TaggedVal*(Str) or TaggedVal*(Object error) on failure.
#[no_mangle]
pub unsafe extern "C" fn lin_fs_read_file(path: *const u8) -> *mut u8 {
    let path_str = match resolve_lin_str(path) {
        Some(s) => s,
        None => return make_error_tagged("invalid UTF-8 path"),
    };
    match read_string(Path::new(&path_str)) {
        Ok(text) => alloc_tagged(TAG_STR, text as u64),
        Err(e) => make_error_tagged(&path_error(&path_str, e)),
    }
}

const NOT_TEXT: &str = "stream did not contain valid UTF-8";
const FILE_TOO_LONG: &str = "file is larger than 4 GB, the most a String can hold";

/// A file's content, in the memory it was read into if its length was as the file system said.
enum Content<T> {
    Whole(T),
    /// The length was not known, or changed while the file was read.
    Other(Vec<u8>),
}

/// Read into `len` bytes at `into` until they are full or the file ends; the count read.
unsafe fn read_into(file: &File, into: *mut u8, len: usize) -> std::io::Result<usize> {
    use std::os::fd::AsRawFd;
    // Some systems refuse a count above `i32::MAX`.
    const MOST_AT_ONCE: usize = 1 << 30;
    let mut got = 0;
    while got < len {
        // SAFETY: the caller owns `len` bytes at `into`, of which `got` are filled.
        match libc::read(file.as_raw_fd(), into.add(got).cast(), (len - got).min(MOST_AT_ONCE)) {
            0 => break,
            n if n > 0 => got += n as usize,
            _ => {
                let error = std::io::Error::last_os_error();
                if error.kind() != std::io::ErrorKind::Interrupted {
                    return Err(error);
                }
            }
        }
    }
    Ok(got)
}

/// Read `file`, of `size` bytes by its metadata, straight into the value `make` gives for that size,
/// so that its content is held once. `free` releases that value when it is not the answer.
unsafe fn read_whole<T>(
    mut file: &File,
    size: usize,
    make: impl FnOnce(usize) -> (T, *mut u8),
    free: impl FnOnce(T),
) -> std::io::Result<Content<T>> {
    let mut all = Vec::new();
    // A pipe or a file of `/proc` says it has no bytes.
    if size > 0 {
        let (value, into) = make(size);
        if into.is_null() {
            free(value);
            return Err(std::io::ErrorKind::OutOfMemory.into());
        }
        let mut more = [0u8];
        let got = read_into(file, into, size);
        let got = match got.and_then(|got| Ok((got, read_into(file, more.as_mut_ptr(), 1)?))) {
            Ok((got, 0)) if got == size => return Ok(Content::Whole(value)),
            Ok(got) => got,
            Err(e) => {
                free(value);
                return Err(e);
            }
        };
        all.extend_from_slice(std::slice::from_raw_parts(into, got.0));
        all.extend_from_slice(&more[..got.1]);
        free(value);
    }
    crate::out_of_memory::recoverable(|| file.read_to_end(&mut all))?;
    Ok(Content::Other(all))
}

/// The file at `path`, and the length it says it has.
fn open_sized(path: &Path) -> std::io::Result<(File, u64)> {
    let file = File::open(path)?;
    let meta = file.metadata()?;
    let size = if meta.is_file() { meta.len() } else { 0 };
    Ok((file, size))
}

/// The text of the file at `path` as a new `String`.
unsafe fn read_string(path: &Path) -> Result<*mut LinString, String> {
    let message = |e: std::io::Error| e.to_string();
    let (file, size) = open_sized(path).map_err(message)?;
    // Before the file is read, so that no memory is reserved for one which cannot be returned.
    let size = usize::try_from(size).ok().filter(|&size| string_len(size).is_some());
    let size = size.ok_or_else(|| FILE_TOO_LONG.to_string())?;
    let content = read_whole(
        &file,
        size,
        |size| {
            let text = string_alloc_uninit(size);
            (text, (*text).data.as_mut_ptr())
        },
        |text| lin_string_release(text),
    );
    match content.map_err(message)? {
        Content::Whole(text) => {
            let bytes = std::slice::from_raw_parts((*text).data.as_ptr(), size);
            if std::str::from_utf8(bytes).is_err() {
                lin_string_release(text);
                return Err(NOT_TEXT.to_string());
            }
            Ok(text)
        }
        Content::Other(bytes) => {
            let text = std::str::from_utf8(&bytes).map_err(|_| NOT_TEXT.to_string())?;
            string_len(text.len()).ok_or_else(|| FILE_TOO_LONG.to_string())?;
            Ok(make_string(text))
        }
    }
}

/// Write string content to file. Returns null on success, error object on failure.
#[no_mangle]
pub unsafe extern "C" fn lin_fs_write_file(path: *const u8, content: *const u8) -> *mut u8 {
    let path_str = match resolve_lin_str(path) {
        Some(s) => s,
        None => return make_error_tagged("invalid path"),
    };
    let content_str = match borrow_content(content) {
        Some(s) => s,
        None => return make_error_tagged("invalid content"),
    };
    match std::fs::write(&path_str, content_str.as_bytes()) {
        Ok(_) => std::ptr::null_mut(),
        Err(e) => make_error_tagged(&path_error(&path_str, e)),
    }
}

/// Append string content to file. Returns null on success, error object on failure.
#[no_mangle]
pub unsafe extern "C" fn lin_fs_append_file(path: *const u8, content: *const u8) -> *mut u8 {
    let path_str = match resolve_lin_str(path) {
        Some(s) => s,
        None => return make_error_tagged("invalid path"),
    };
    let content_str = match borrow_content(content) {
        Some(s) => s,
        None => return make_error_tagged("invalid content"),
    };
    let mut file = match std::fs::OpenOptions::new().create(true).append(true).open(&path_str) {
        Ok(f) => f,
        Err(e) => return make_error_tagged(&path_error(&path_str, e)),
    };
    match file.write_all(content_str.as_bytes()) {
        Ok(_) => std::ptr::null_mut(),
        Err(e) => make_error_tagged(&path_error(&path_str, e)),
    }
}

/// Check if file exists. Returns u8 bool.
#[no_mangle]
pub unsafe extern "C" fn lin_fs_exists(path: *const u8) -> u8 {
    let path_str = match resolve_lin_str(path) {
        Some(s) => s,
        None => return 0,
    };
    Path::new(&path_str).exists() as u8
}

/// Check if path is a regular file. Returns u8 bool.
#[no_mangle]
pub unsafe extern "C" fn lin_fs_is_file(path: *const u8) -> u8 {
    let path_str = match resolve_lin_str(path) {
        Some(s) => s,
        None => return 0,
    };
    Path::new(&path_str).is_file() as u8
}

/// Check if path is a directory. Returns u8 bool.
#[no_mangle]
pub unsafe extern "C" fn lin_fs_is_dir(path: *const u8) -> u8 {
    let path_str = match resolve_lin_str(path) {
        Some(s) => s,
        None => return 0,
    };
    Path::new(&path_str).is_dir() as u8
}

/// A `FileStat | Error` success value (PERFORMANCE.md § Runtime-built records): the sealed `FileStat` in the caller's layout,
/// boxed as `TaggedVal(TAG_RECORD)` (the box takes the struct's only reference).
unsafe fn make_filestat(
    meta: &std::fs::Metadata,
    is_symlink: bool,
    named_desc: *const u8,
    heap_desc: *const u8,
) -> *mut u8 {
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

    use crate::tagged::{TAG_BOOL, TAG_INT32, TAG_INT64};
    let tv = |tag: u8, payload: u64| TaggedVal { tag, _pad: [0; 7], payload };
    let fields = [
        ("size", tv(TAG_INT64, size as u64)),
        ("modified", tv(TAG_INT64, modified as u64)),
        ("created", tv(TAG_INT64, created as u64)),
        ("isFile", tv(TAG_BOOL, is_file as u64)),
        ("isDir", tv(TAG_BOOL, is_dir as u64)),
        ("isSymlink", tv(TAG_BOOL, is_symlink as u64)),
        ("mode", tv(TAG_INT32, mode as i64 as u64)),
    ];
    crate::sealed::boxed_record_from_fields(&fields, named_desc, heap_desc)
}

/// File metadata, following symlinks (reports the target). Declared `=> FileStat | Error`, so
/// (PERFORMANCE.md § Runtime-built records) the call passes `FileStat`'s descriptors: on success the result is a boxed sealed
/// `FileStat` (isSymlink always false here), on failure the error object.
#[no_mangle]
pub unsafe extern "C-unwind" fn lin_fs_stat(path: *const u8, named_desc: *const u8, heap_desc: *const u8) -> *mut u8 {
    let path_str = match resolve_lin_str(path) {
        Some(s) => s,
        None => return make_error_tagged("invalid path"),
    };
    match std::fs::metadata(&path_str) {
        Err(e) => make_error_tagged(&path_error(&path_str, e)),
        // A following stat resolved the link, so the result describes the target: isSymlink=false.
        Ok(meta) => make_filestat(&meta, false, named_desc, heap_desc),
    }
}

/// Like `stat`, but does NOT follow a final symlink: reports metadata about the link itself
/// (isSymlink=true when `path` is a symbolic link). Same ABI as `lin_fs_stat`.
#[no_mangle]
pub unsafe extern "C-unwind" fn lin_fs_lstat(path: *const u8, named_desc: *const u8, heap_desc: *const u8) -> *mut u8 {
    let path_str = match resolve_lin_str(path) {
        Some(s) => s,
        None => return make_error_tagged("invalid path"),
    };
    match std::fs::symlink_metadata(&path_str) {
        Err(e) => make_error_tagged(&path_error(&path_str, e)),
        Ok(meta) => {
            let is_symlink = meta.file_type().is_symlink();
            make_filestat(&meta, is_symlink, named_desc, heap_desc)
        }
    }
}

/// List directory entries. Returns TaggedVal*(Array of Str) on success, TaggedVal*(Object error) on failure.
#[no_mangle]
pub unsafe extern "C-unwind" fn lin_fs_list_dir(path: *const u8) -> *mut u8 {
    let path_str = match resolve_lin_str(path) {
        Some(s) => s,
        None => return make_error_tagged("invalid UTF-8 path"),
    };
    let folder = Path::new(&path_str);
    let entries = match read_folder(folder) {
        Ok(entries) => entries,
        Err(e) => return make_error_tagged(&path_error(folder, e)),
    };
    let arr = lin_array_alloc(8);
    for (name, _) in &entries {
        match name_in(folder, name) {
            Ok(name) => push_name(arr, name),
            Err(e) => {
                lin_array_release(arr);
                return make_error_tagged(&e);
            }
        }
    }
    alloc_tagged(TAG_ARRAY, arr as u64)
}

/// `error` with the path it happened at.
pub(crate) fn path_error(path: impl AsRef<Path>, error: impl std::fmt::Display) -> String {
    format!("{}: {error}", path.as_ref().display())
}

/// The name of an entry of `folder`. One which is not UTF-8 cannot be a `String` that opens it again.
fn name_in<'a>(folder: &Path, name: &'a OsStr) -> Result<&'a str, String> {
    name.to_str()
        .ok_or_else(|| format!("{}: the name {} is not valid UTF-8", folder.display(), name.to_string_lossy()))
}

/// Why `path`, which is not UTF-8, cannot be a `String`.
fn unnameable_path(path: &Path) -> String {
    let mut folder = PathBuf::new();
    for part in path.components() {
        if let Err(message) = name_in(&folder, part.as_os_str()) {
            return message;
        }
        folder.push(part);
    }
    format!("{}: the path is not valid UTF-8", path.display())
}

/// The entries of `folder`, each with whether it is itself a folder, in the order the system gives
/// them. The folder is closed on return.
fn read_folder(folder: &Path) -> std::io::Result<Vec<(OsString, bool)>> {
    let mut found = Vec::new();
    for entry in std::fs::read_dir(folder)? {
        let entry = entry?;
        match entry.file_type() {
            Ok(kind) => found.push((entry.file_name(), kind.is_dir())),
            // Removed since it was listed.
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
            Err(e) => return Err(e),
        }
    }
    Ok(found)
}

unsafe fn push_name(arr: *mut LinArray, name: &str) {
    let mut tv: TaggedVal = std::mem::zeroed();
    tv.tag = TAG_STR;
    tv.payload = make_string(name) as u64;
    crate::array::lin_array_push_tagged(arr, &tv as *const TaggedVal as *const u8);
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
        Err(e) => make_error_tagged(&path_error(&path_str, e)),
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
        Err(e) => make_error_tagged(&path_error(&path_str, e)),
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
        Err(e) => make_error_tagged(&path_error(&path_str, e)),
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
    if is_link_to(&from_str, &to_str) {
        return make_error_tagged(&path_error(format!("{from_str} to {to_str}"), "source is a link to the destination"));
    }
    match std::fs::rename(&from_str, &to_str) {
        Ok(_) => std::ptr::null_mut(),
        Err(e) => make_error_tagged(&path_error(format!("{from_str} to {to_str}"), e)),
    }
}

/// Read lines from file. Returns TaggedVal*(Array of Str) on success, TaggedVal*(Object error) on failure.
#[no_mangle]
pub unsafe extern "C-unwind" fn lin_fs_read_lines(path: *const u8) -> *mut u8 {
    let path_str = match resolve_lin_str(path) {
        Some(s) => s,
        None => return make_error_tagged("invalid UTF-8 path"),
    };
    let arr = lin_array_alloc(8);
    match each_line(Path::new(&path_str), |line| push_name(arr, line)) {
        Ok(()) => alloc_tagged(TAG_ARRAY, arr as u64),
        Err(e) => {
            lin_array_release(arr);
            make_error_tagged(&path_error(&path_str, e))
        }
    }
}

/// Give `found` each line of the file at `path`, as `str::lines` splits it, holding no more of the
/// file than a buffer and the line across its end.
fn each_line(path: &Path, mut found: impl FnMut(&str)) -> Result<(), String> {
    const BUFFER: u64 = 64 * 1024;
    let message = |e: std::io::Error| e.to_string();
    let (file, size) = open_sized(path).map_err(message)?;
    let mut reader = BufReader::with_capacity(if size == 0 { BUFFER } else { size.min(BUFFER) } as usize, file);
    let mut line = |bytes: &[u8]| {
        let text = std::str::from_utf8(bytes).map_err(|_| NOT_TEXT.to_string())?;
        if string_len(text.len()).is_none() {
            return Err("a line is larger than 4 GB, the most a String can hold".to_string());
        }
        found(text);
        Ok(())
    };
    let ended = |bytes: &'_ [u8]| bytes.strip_suffix(b"\r").unwrap_or(bytes).len();
    // The start of a line whose end is not yet in the buffer.
    let mut held: Vec<u8> = Vec::new();
    loop {
        let buffer = match reader.fill_buf() {
            Ok(buffer) => buffer,
            Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
            Err(e) => return Err(message(e)),
        };
        if buffer.is_empty() {
            break;
        }
        let mut start = 0;
        for end in memchr::memchr_iter(b'\n', buffer) {
            let part = &buffer[start..end];
            if held.is_empty() {
                line(&part[..ended(part)])?;
            } else {
                held.extend_from_slice(part);
                line(&held[..ended(&held)])?;
                held.clear();
            }
            start = end + 1;
        }
        held.extend_from_slice(&buffer[start..]);
        let read = buffer.len();
        reader.consume(read);
    }
    if !held.is_empty() {
        line(&held)?;
    }
    Ok(())
}

/// The device and inode of the file a path names, following links.
#[cfg(unix)]
pub(crate) fn file_id(meta: &std::fs::Metadata) -> (u64, u64) {
    use std::os::unix::fs::MetadataExt;
    (meta.dev(), meta.ino())
}

/// Whether two paths name one file, following links.
#[cfg(unix)]
fn is_same_file(a: &str, b: &str) -> bool {
    matches!((std::fs::metadata(a), std::fs::metadata(b)), (Ok(a), Ok(b)) if file_id(&a) == file_id(&b))
}

/// Without inode numbers a hard link is not recognised.
#[cfg(not(unix))]
fn is_same_file(a: &str, b: &str) -> bool {
    matches!((std::fs::canonicalize(a), std::fs::canonicalize(b)), (Ok(a), Ok(b)) if a == b)
}

/// Whether `from` is a symbolic link naming the file `to`: renaming it over `to` would replace the
/// file with a link to itself.
fn is_link_to(from: &str, to: &str) -> bool {
    let link = |path: &str| std::fs::symlink_metadata(path).map(|m| m.file_type().is_symlink());
    matches!((link(from), link(to)), (Ok(true), Ok(false))) && is_same_file(from, to)
}

/// `path` without trailing separators or `.` components. A path ending in either resolves a link
/// before it, so what is removed is decided by this one.
fn without_trailing(path: &Path) -> PathBuf {
    path.components().collect()
}

fn remove(path: &Path, recursive: bool) -> std::io::Result<()> {
    let plain = without_trailing(path);
    match std::fs::symlink_metadata(&plain) {
        // A link goes by itself, whatever it names. Windows removes a directory link as a directory.
        Ok(meta) if meta.file_type().is_symlink() => {
            std::fs::remove_file(&plain).or_else(|e| std::fs::remove_dir(&plain).map_err(|_| e))
        }
        Ok(meta) if meta.is_dir() && recursive => std::fs::remove_dir_all(&plain),
        // As written, so that `file/` stays an error.
        _ => std::fs::remove_file(path),
    }
}

/// What to name when removing the tree at `root` has failed, which `remove_dir_all` does not say: the
/// first folder left which cannot be listed, or entry of one which cannot be changed, else `root`.
#[cfg(unix)]
fn blocking(root: &Path) -> PathBuf {
    use std::os::unix::ffi::OsStrExt;
    let changeable = |folder: &Path| {
        std::ffi::CString::new(folder.as_os_str().as_bytes())
            // SAFETY: `path` is NUL-terminated.
            .is_ok_and(|path| unsafe { libc::access(path.as_ptr(), libc::W_OK | libc::X_OK) } == 0)
    };
    if !std::fs::symlink_metadata(root).is_ok_and(|m| m.is_dir()) {
        return root.to_path_buf();
    }
    let mut folders = vec![root.to_path_buf()];
    while let Some(folder) = folders.pop() {
        let Ok(entries) = read_folder(&folder) else { return folder };
        if let Some((name, _)) = entries.first() {
            if !changeable(&folder) {
                return folder.join(name);
            }
        }
        folders.extend(entries.iter().filter(|(_, is_dir)| *is_dir).map(|(name, _)| folder.join(name)));
    }
    root.to_path_buf()
}

#[cfg(not(unix))]
fn blocking(root: &Path) -> PathBuf {
    root.to_path_buf()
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
    // `copy` empties the destination before it reads the source.
    if is_same_file(&src_str, &dst_str) {
        return make_error_tagged(&path_error(format!("{src_str} to {dst_str}"), "source and destination are the same file"));
    }
    match std::fs::copy(&src_str, &dst_str) {
        Ok(_) => std::ptr::null_mut(),
        Err(e) => make_error_tagged(&path_error(format!("{src_str} to {dst_str}"), e)),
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
    let path = Path::new(&path_str);
    match remove(path, recursive != 0) {
        Ok(_) => std::ptr::null_mut(),
        Err(e) if recursive != 0 => make_error_tagged(&path_error(&blocking(path), e)),
        Err(e) => make_error_tagged(&path_error(path, e)),
    }
}

/// List all files recursively under path. Returns TaggedVal*(Array of Str) on success, error on failure.
/// Paths are relative to the given root directory.
#[no_mangle]
pub unsafe extern "C-unwind" fn lin_fs_list_dir_all(path: *const u8) -> *mut u8 {
    let path_str = match resolve_lin_str(path) {
        Some(s) => s,
        None => return make_error_tagged("invalid UTF-8 path"),
    };
    let arr = lin_array_alloc(8);
    match walk_tree(Path::new(&path_str), read_folder, |name| push_name(arr, name)) {
        Ok(()) => alloc_tagged(TAG_ARRAY, arr as u64),
        Err(e) => {
            lin_array_release(arr);
            make_error_tagged(&e)
        }
    }
}

/// Give `found` every path below `root`, relative to it, each folder before what it holds. One folder
/// is open at a time, and depth costs no stack.
fn walk_tree(
    root: &Path,
    read: impl Fn(&Path) -> std::io::Result<Vec<(OsString, bool)>>,
    mut found: impl FnMut(&str),
) -> Result<(), String> {
    use std::io::ErrorKind::{NotADirectory, NotFound};
    let mut path = String::new();
    // The folders being listed, outermost first: how much of `path` names each, and what is left of it.
    let mut open = vec![(0, read(root).map_err(|e| path_error(root, e))?.into_iter())];
    while let Some((folder, entries)) = open.last_mut() {
        path.truncate(*folder);
        let Some((name, is_dir)) = entries.next() else {
            open.pop();
            continue;
        };
        let name = match name.to_str() {
            Some(name) => name,
            None => return name_in(&root.join(&path), &name).map(drop),
        };
        if !path.is_empty() {
            path.push('/');
        }
        path.push_str(name);
        if !is_dir {
            found(&path);
            continue;
        }
        let below = root.join(&path);
        match read(&below) {
            Ok(children) => {
                found(&path);
                open.push((path.len(), children.into_iter()));
            }
            // Gone since it was listed, so it is not part of the listing.
            Err(e) if matches!(e.kind(), NotFound | NotADirectory) => {}
            Err(e) => return Err(path_error(&below, e)),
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
    match read_byte_array(Path::new(&path_str)) {
        Ok(arr) => alloc_tagged(TAG_ARRAY, arr as u64),
        Err(e) => make_error_tagged(&path_error(&path_str, e)),
    }
}

/// The bytes of the file at `path` as a new `UInt8[]`.
unsafe fn read_byte_array(path: &Path) -> std::io::Result<*mut LinArray> {
    let (file, size) = open_sized(path)?;
    let make = |size: usize| {
        let arr = lin_flat_array_alloc_u8(size as u64);
        (arr, (*arr).data as *mut u8)
    };
    let size = usize::try_from(size).map_err(|_| std::io::Error::from(std::io::ErrorKind::OutOfMemory))?;
    // This buffer may be refused: the file is then an `Error`, not the end of the program.
    let may_fail = |size| crate::out_of_memory::recoverable(|| make(size));
    let free = |arr: *mut LinArray| {
        if (*arr).data.is_null() {
            crate::array::free_without_data(arr)
        } else {
            lin_array_release(arr)
        }
    };
    Ok(match read_whole(&file, size, may_fail, free)? {
        Content::Whole(arr) => {
            (*arr).len = size as u64;
            arr
        }
        Content::Other(bytes) => {
            let (arr, data) = make(bytes.len());
            std::ptr::copy_nonoverlapping(bytes.as_ptr(), data, bytes.len());
            (*arr).len = bytes.len() as u64;
            arr
        }
    })
}

/// Write a UInt8[] byte buffer as raw bytes to a file.
/// arr is a TaggedVal*(Array) or raw LinArray*; the inner array is normally a
/// flat UInt8 array (read directly from its u8 data) but a tagged array is also
/// tolerated (each element read via lin_array_get_tagged).
/// Returns null on success, error on failure.
#[no_mangle]
pub unsafe extern "C-unwind" fn lin_fs_write_file_bytes(path: *const u8, arr: *const u8) -> *mut u8 {
    let path_str = match resolve_lin_str(path) {
        Some(s) => s,
        None => return make_error_tagged("invalid UTF-8 path"),
    };
    if arr.is_null() {
        return make_error_tagged("null array");
    }
    let lin_arr = crate::tagged::list_arg(arr);
    let len = lin_array_length(lin_arr) as usize;
    let mut boxed: Vec<u8> = Vec::new();
    let elem_tag = (*lin_arr).elem_tag;
    let bytes: &[u8] = if len > 0 && (elem_tag == crate::tagged::TAG_UINT8 || elem_tag == crate::tagged::TAG_INT8) {
        std::slice::from_raw_parts((*lin_arr).data as *const u8, len)
    } else {
        boxed.reserve(len);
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
            boxed.push(val);
        }
        &boxed
    };
    match std::fs::write(&path_str, bytes) {
        Ok(_) => std::ptr::null_mut(),
        Err(e) => make_error_tagged(&path_error(&path_str, e)),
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
    let lin_arr = crate::tagged::list_arg(arr);
    let len = lin_array_length(lin_arr) as usize;
    // Each element's `LinString*` is read from the array's payload, as `lin_string_join_arr` does:
    // `lin_array_get_tagged` would box and retain it.
    let line = |i: usize| {
        let s = (*(*lin_arr).data.add(i)).payload as *const crate::string::LinString;
        if s.is_null() {
            return "";
        }
        let slice = std::slice::from_raw_parts((*s).data.as_ptr(), (*s).len as usize);
        std::str::from_utf8(slice).unwrap_or_default()
    };
    match write_each_line(Path::new(&path_str), len, line) {
        Ok(_) => std::ptr::null_mut(),
        Err(e) => make_error_tagged(&path_error(&path_str, e)),
    }
}

/// Write `len` lines to the file at `path`, each ended by a newline, and a newline alone for none.
fn write_each_line<'a>(path: &Path, len: usize, line: impl Fn(usize) -> &'a str) -> std::io::Result<()> {
    let mut out = BufWriter::with_capacity(64 * 1024, File::create(path)?);
    for i in 0..len {
        out.write_all(line(i).as_bytes())?;
        out.write_all(b"\n")?;
    }
    if len == 0 {
        out.write_all(b"\n")?;
    }
    out.flush()
}

/// Expand a shell-glob `pattern` to every matching path, sorted, as a TaggedVal*(Array of Str).
/// No-match is an ordinary empty array (NOT an error); only a malformed pattern is an Error.
/// A folder which cannot be read gives nothing, matching shell tolerance.
#[no_mangle]
pub unsafe extern "C-unwind" fn lin_fs_glob(pattern: *const u8) -> *mut u8 {
    let pat = match resolve_lin_str(pattern) {
        Some(s) => s,
        None => return make_error_tagged("invalid UTF-8 pattern"),
    };
    let paths = match crate::glob_walk::glob_paths(&pat) {
        Ok(p) => p,
        // A malformed pattern (e.g. an unterminated `[`-class) is the only Error outcome.
        Err(e) => return make_error_tagged(&e.to_string()),
    };
    let arr = lin_array_alloc(8);
    for path in paths {
        let Some(name) = path.to_str() else {
            crate::array::lin_array_release(arr);
            return make_error_tagged(&unnameable_path(&path));
        };
        let s = make_string(name);
        let mut tv: TaggedVal = std::mem::zeroed();
        tv.tag = TAG_STR;
        tv.payload = s as u64;
        crate::array::lin_array_push_tagged(arr, &tv as *const TaggedVal as *const u8);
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
    // The name is joined to the temp folder, so a separator in either part would lead out of it.
    if [&prefix_str, &suffix_str].iter().any(|part| part.chars().any(std::path::is_separator)) {
        return make_error_tagged("a temp file prefix or suffix cannot contain a path separator");
    }
    if let Some(error) = unnameable_temp_folder() {
        return error;
    }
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
    if let Some(error) = unnameable_temp_folder() {
        return error;
    }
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
            Err(e) => make_error_tagged(&path_error(&path_str, e)),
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
            Err(e) => make_error_tagged(&path_error(format!("{link_str} to {target_str}"), e)),
        }
    }
    #[cfg(not(unix))]
    {
        let _ = (target_str, link_str);
        make_error_tagged("symlink is not supported on this platform")
    }
}

/// `found` as a tagged `String`, or an `Error` naming `from` if it is not UTF-8.
unsafe fn path_string(from: &str, what: &str, found: &Path) -> *mut u8 {
    match found.to_str() {
        Some(found) => alloc_tagged(TAG_STR, make_string(found) as u64),
        None => make_error_tagged(&format!("{from}: {what} {} is not valid UTF-8", found.display())),
    }
}

/// The `Error` for a temp folder whose own name is not UTF-8, so that nothing is made in it.
unsafe fn unnameable_temp_folder() -> Option<*mut u8> {
    let folder = std::env::temp_dir();
    folder.to_str().is_none().then(|| {
        make_error_tagged(&format!("the temp folder {} is not valid UTF-8", folder.display()))
    })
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
        Ok(target) => path_string(&path_str, "the link target", &target),
        Err(e) => make_error_tagged(&path_error(&path_str, e)),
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
        Err(e) => return make_error_tagged(&path_error(&path_str, e)),
    }
    // Bump mtime to "now" so an existing file is freshened (matches touch(1)).
    let now = std::time::SystemTime::now();
    let ftime = std::fs::FileTimes::new().set_modified(now).set_accessed(now);
    match std::fs::OpenOptions::new().write(true).open(&path_str)
        .and_then(|f| f.set_times(ftime))
    {
        Ok(_) => std::ptr::null_mut(),
        Err(e) => make_error_tagged(&path_error(&path_str, e)),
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
        Ok(canon) => path_string(&path_str, "the resolved path", &canon),
        Err(e) => make_error_tagged(&path_error(&path_str, e)),
    }
}

#[cfg(test)]
mod walk_tests {
    use super::walk_tree;
    use std::io::{Error, ErrorKind};
    use std::path::Path;

    fn walked(gone: ErrorKind) -> (Result<(), String>, Vec<String>) {
        let mut found = Vec::new();
        let read = |folder: &Path| match folder.to_str().unwrap() {
            "r" => Ok(vec![("a".into(), true), ("lost".into(), true), ("z".into(), false)]),
            "r/a" => Ok(vec![("f".into(), false)]),
            _ => Err(Error::from(gone)),
        };
        let result = walk_tree(Path::new("r"), read, |path| found.push(path.to_string()));
        (result, found)
    }

    #[test]
    fn a_folder_gone_before_it_is_read_is_left_out() {
        for gone in [ErrorKind::NotFound, ErrorKind::NotADirectory] {
            let (result, found) = walked(gone);
            assert_eq!(result, Ok(()));
            assert_eq!(found, ["a", "a/f", "z"]);
        }
    }

    #[test]
    fn a_folder_which_cannot_be_read_is_named() {
        let (result, _) = walked(ErrorKind::PermissionDenied);
        assert!(result.unwrap_err().starts_with("r/lost: "));
    }
}

#[cfg(test)]
mod path_tests {
    use super::without_trailing;
    use std::path::{Path, PathBuf};

    #[test]
    fn trailing_separators_and_dots_go_and_nothing_becomes_empty() {
        for (path, plain) in [("a/link/", "a/link"), ("a/link/.", "a/link"), ("link//", "link"), ("./", "."), (".", "."), ("/", "/"), ("//", "/"), ("a/..", "a/..")] {
            assert_eq!(without_trailing(Path::new(path)), PathBuf::from(plain), "{path}");
        }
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
                let s = lin_string_from_bytes(word.as_ptr(), word.len());
                let payload = s as u64;
                lin_array_push(arr, &payload as *const u64 as *const u8, TAG_STR);
            }
            let arr_tagged = alloc_tagged(TAG_ARRAY, arr as u64);

            // Path string as a TaggedVal*(Str), matching how Lin passes a String arg.
            let path = "/tmp/lin_write_lines_unit_test.txt";
            let path_str = lin_string_from_bytes(path.as_ptr(), path.len());
            let path_tagged = alloc_tagged(TAG_STR, path_str as u64);

            let res = lin_fs_write_lines(path_tagged as *const u8, arr_tagged as *const u8);
            assert!(res.is_null(), "write_lines should succeed (null = ok)");

            let written = std::fs::read_to_string(path).expect("file should exist");
            assert_eq!(written, "foo\nbar\nbaz\n");
            let _ = std::fs::remove_file(path);
        }
    }
}
