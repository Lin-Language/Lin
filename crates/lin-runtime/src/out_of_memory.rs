//! Says so when memory runs out, wherever in the runtime the allocation was. mimalloc reports the
//! failure on its slow path, where it also has the size, so allocating costs nothing for this.

use std::cell::Cell;

thread_local! {
    static RECOVERABLE: Cell<bool> = const { Cell::new(false) };
}

/// Run `f`, whose allocations are allowed to fail: it gets null or `OutOfMemory` and answers for it.
pub(crate) fn recoverable<T>(f: impl FnOnce() -> T) -> T {
    struct Restore(bool);
    impl Drop for Restore {
        fn drop(&mut self) {
            RECOVERABLE.set(self.0);
        }
    }
    let _restore = Restore(RECOVERABLE.replace(true));
    f()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_panic_leaves_allocations_as_fatal_as_before() {
        let caught = std::panic::catch_unwind(|| recoverable(|| panic!("in a recoverable read")));
        assert!(caught.is_err());
        assert!(!RECOVERABLE.get());
    }
}

#[cfg(all(feature = "mimalloc-allocator", not(feature = "leak-count")))]
mod hook {
    use std::ffi::{c_char, c_int, c_void, CStr};
    use std::sync::atomic::{AtomicBool, Ordering};

    const SHOW_ERRORS: c_int = 0;
    const SHOW_STATS: c_int = 1;
    const VERBOSE: c_int = 2;
    /// What comes before the size in each of mimalloc's reports of a request it cannot meet.
    const FAILURES: [&[u8]; 2] = [b"unable to allocate memory (", b"allocation request is too large ("];

    /// Whether the environment asked for mimalloc's own messages.
    static ASKED_FOR: AtomicBool = AtomicBool::new(false);

    extern "C" {
        fn mi_option_is_enabled(option: c_int) -> bool;
        fn mi_option_enable(option: c_int);
        fn mi_register_output(out: unsafe extern "C-unwind" fn(*const c_char, *mut c_void), arg: *mut c_void);
    }

    fn write_err(bytes: &[u8]) {
        // SAFETY: writes a slice to standard error.
        unsafe {
            libc::write(2, bytes.as_ptr().cast(), bytes.len() as _);
        }
    }

    fn size_asked(message: &[u8]) -> Option<&[u8]> {
        let rest = FAILURES.iter().find_map(|failure| {
            let at = message.windows(failure.len()).position(|w| w == *failure)?;
            Some(&message[at + failure.len()..])
        })?;
        Some(&rest[..rest.iter().take_while(|b| b.is_ascii_digit()).count()])
    }

    /// Everything mimalloc would print comes here. Nothing in it may allocate.
    unsafe extern "C-unwind" fn on_message(message: *const c_char, _: *mut c_void) {
        let bytes = CStr::from_ptr(message).to_bytes();
        if let Some(size) = size_asked(bytes).filter(|_| !super::RECOVERABLE.get()) {
            // What a fault's `exit` would have written out. Other exit handlers could allocate.
            crate::stream::flush_sinks();
            libc::fflush(std::ptr::null_mut());
            write_err(b"Runtime error: out of memory (");
            write_err(size);
            write_err(b" bytes asked for)\n");
            libc::_exit(1);
        }
        if ASKED_FOR.load(Ordering::Relaxed) {
            write_err(bytes);
        }
    }

    /// # Safety
    /// Call before the program's own threads exist.
    pub(crate) unsafe fn report() {
        let asked = [SHOW_ERRORS, SHOW_STATS, VERBOSE].iter().any(|&o| mi_option_is_enabled(o));
        ASKED_FOR.store(asked, Ordering::Relaxed);
        mi_register_output(on_message, std::ptr::null_mut());
        mi_option_enable(SHOW_ERRORS);
    }
}

#[cfg(all(feature = "mimalloc-allocator", not(feature = "leak-count")))]
pub(crate) use hook::report;
