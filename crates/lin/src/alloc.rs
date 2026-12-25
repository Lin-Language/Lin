//! `lin` allocates from mimalloc, LLVM included, without transparent huge pages (PERFORMANCE.md).
//!
//! These definitions are in the `lin` executable alone, so they change nothing in the runtime
//! library that compiled programs link, which has its own allocator.

use std::ffi::{c_int, c_long, c_void};

use libmimalloc_sys as _;

extern "C" {
    fn mi_malloc(size: usize) -> *mut c_void;
    fn mi_calloc(count: usize, size: usize) -> *mut c_void;
    fn mi_realloc(p: *mut c_void, size: usize) -> *mut c_void;
    fn mi_reallocarray(p: *mut c_void, count: usize, size: usize) -> *mut c_void;
    fn mi_free(p: *mut c_void);
    fn mi_memalign(alignment: usize, size: usize) -> *mut c_void;
    fn mi_aligned_alloc(alignment: usize, size: usize) -> *mut c_void;
    fn mi_posix_memalign(out: *mut *mut c_void, alignment: usize, size: usize) -> c_int;
    fn mi_valloc(size: usize) -> *mut c_void;
    fn mi_pvalloc(size: usize) -> *mut c_void;
    fn mi_usable_size(p: *const c_void) -> usize;
    fn mi_option_set(option: c_int, value: c_long);
}

macro_rules! forward {
    ($($name:ident => $to:ident($($arg:ident: $ty:ty),*) $(-> $ret:ty)?;)*) => {$(
        #[no_mangle]
        unsafe extern "C" fn $name($($arg: $ty),*) $(-> $ret)? {
            $to($($arg),*)
        }
    )*};
}

forward! {
    malloc => mi_malloc(size: usize) -> *mut c_void;
    calloc => mi_calloc(count: usize, size: usize) -> *mut c_void;
    realloc => mi_realloc(p: *mut c_void, size: usize) -> *mut c_void;
    reallocarray => mi_reallocarray(p: *mut c_void, count: usize, size: usize) -> *mut c_void;
    free => mi_free(p: *mut c_void);
    memalign => mi_memalign(alignment: usize, size: usize) -> *mut c_void;
    aligned_alloc => mi_aligned_alloc(alignment: usize, size: usize) -> *mut c_void;
    posix_memalign => mi_posix_memalign(out: *mut *mut c_void, alignment: usize, size: usize) -> c_int;
    valloc => mi_valloc(size: usize) -> *mut c_void;
    pvalloc => mi_pvalloc(size: usize) -> *mut c_void;
    malloc_usable_size => mi_usable_size(p: *const c_void) -> usize;
}

/// `mi_option_allow_thp` in mimalloc 3's `mi_option_t`.
const MI_OPTION_ALLOW_THP: c_int = 43;

/// What `PR_GET_THP_DISABLE` said when `lin` started.
static THP_DISABLED_AT_START: std::sync::atomic::AtomicI32 = std::sync::atomic::AtomicI32::new(-1);

/// Runs before the shared libraries' constructors, which allocate.
#[used]
#[link_section = ".preinit_array"]
static BEFORE_ANY_ALLOCATION: extern "C" fn() = {
    extern "C" fn before_any_allocation() {
        // SAFETY: neither call allocates.
        unsafe {
            THP_DISABLED_AT_START.store(libc::prctl(libc::PR_GET_THP_DISABLE, 0, 0, 0, 0), std::sync::atomic::Ordering::Relaxed);
            mi_option_set(MI_OPTION_ALLOW_THP, 0);
        }
    }
    before_any_allocation
};

/// With huge pages off, mimalloc also disables them for the whole process, which the programs `lin`
/// runs would inherit. Put that back; mimalloc goes on not asking for them.
pub fn restore_process_huge_pages() {
    let at_start = THP_DISABLED_AT_START.load(std::sync::atomic::Ordering::Relaxed);
    if at_start == 0 {
        // SAFETY: changes a flag of this process.
        unsafe {
            libc::prctl(libc::PR_SET_THP_DISABLE, 0, 0, 0, 0);
        }
    }
}

#[cfg(test)]
mod tests {
    /// `MI_OPTION_ALLOW_THP` is a bare index, which another mimalloc version would give to another
    /// option. The test harness does not run `main`, so what the option did is still in place.
    #[test]
    fn the_option_index_is_still_allow_thp() {
        if super::THP_DISABLED_AT_START.load(std::sync::atomic::Ordering::Relaxed) != 0 {
            return;
        }
        // SAFETY: reads a flag of this process.
        assert_eq!(unsafe { libc::prctl(libc::PR_GET_THP_DISABLE, 0, 0, 0, 0) }, 1);
    }
}
