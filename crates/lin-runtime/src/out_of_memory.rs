//! Says so when memory runs out, wherever in the runtime the allocation was. mimalloc reports the
//! failure on its slow path, where it also has the size, so allocating costs nothing for this.

use std::ffi::{c_char, c_int, c_void, CStr};
use std::sync::atomic::{AtomicBool, Ordering};

const SHOW_ERRORS: c_int = 0;
const SHOW_STATS: c_int = 1;
const VERBOSE: c_int = 2;
const FAILURE: &[u8] = b"unable to allocate memory (";

/// Whether the environment asked for mimalloc's own messages.
static ASKED_FOR: AtomicBool = AtomicBool::new(false);

extern "C" {
    fn mi_option_is_enabled(option: c_int) -> bool;
    fn mi_option_enable(option: c_int);
    fn mi_register_output(out: unsafe extern "C" fn(*const c_char, *mut c_void), arg: *mut c_void);
}

fn write_err(bytes: &[u8]) {
    // SAFETY: writes a slice to standard error.
    unsafe {
        libc::write(2, bytes.as_ptr().cast(), bytes.len() as _);
    }
}

/// Everything mimalloc would print comes here. Nothing in it may allocate.
unsafe extern "C" fn on_message(message: *const c_char, _: *mut c_void) {
    let bytes = CStr::from_ptr(message).to_bytes();
    if let Some(rest) = bytes.windows(FAILURE.len()).position(|w| w == FAILURE).map(|at| &bytes[at + FAILURE.len()..]) {
        let size = &rest[..rest.iter().take_while(|b| b.is_ascii_digit()).count()];
        write_err(b"Runtime error: out of memory (");
        write_err(size);
        write_err(b" bytes asked for)\n");
        // Exit handlers could allocate.
        libc::_exit(1);
    }
    if ASKED_FOR.load(Ordering::Relaxed) {
        write_err(bytes);
    }
}

/// # Safety
/// Call before the program's own threads exist.
pub(super) unsafe fn report() {
    let asked = [SHOW_ERRORS, SHOW_STATS, VERBOSE].iter().any(|&o| mi_option_is_enabled(o));
    ASKED_FOR.store(asked, Ordering::Relaxed);
    mi_register_output(on_message, std::ptr::null_mut());
    mi_option_enable(SHOW_ERRORS);
}
