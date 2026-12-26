//! Runtime library for compiled Lin programs.
//! Provides memory management, string operations, array operations, and I/O
//! that are linked into every compiled binary.

#[cfg(all(feature = "mimalloc-allocator", not(feature = "leak-count")))]
#[global_allocator]
static GLOBAL: FastMiMalloc = FastMiMalloc;

/// `mimalloc::MiMalloc` always routes through the `*_aligned` entry points, which cost ~25
/// extra instructions per call over `mi_malloc`/`mi_zalloc`. Every Lin heap object needs at most
/// 8-byte alignment (mimalloc's natural minimum), so take the plain entry points for that case
/// and the aligned ones only for the rare over-aligned layout.
#[cfg(all(feature = "mimalloc-allocator", not(feature = "leak-count")))]
struct FastMiMalloc;

#[cfg(all(feature = "mimalloc-allocator", not(feature = "leak-count")))]
unsafe impl std::alloc::GlobalAlloc for FastMiMalloc {
    #[inline]
    unsafe fn alloc(&self, l: std::alloc::Layout) -> *mut u8 {
        if l.align() <= 8 {
            libmimalloc_sys::mi_malloc(l.size()) as *mut u8
        } else {
            libmimalloc_sys::mi_malloc_aligned(l.size(), l.align()) as *mut u8
        }
    }
    #[inline]
    unsafe fn alloc_zeroed(&self, l: std::alloc::Layout) -> *mut u8 {
        if l.align() <= 8 {
            libmimalloc_sys::mi_zalloc(l.size()) as *mut u8
        } else {
            libmimalloc_sys::mi_zalloc_aligned(l.size(), l.align()) as *mut u8
        }
    }
    #[inline]
    unsafe fn dealloc(&self, p: *mut u8, _l: std::alloc::Layout) {
        libmimalloc_sys::mi_free(p as *mut std::ffi::c_void)
    }
    #[inline]
    unsafe fn realloc(&self, p: *mut u8, l: std::alloc::Layout, new_size: usize) -> *mut u8 {
        if l.align() <= 8 {
            libmimalloc_sys::mi_realloc(p as *mut std::ffi::c_void, new_size) as *mut u8
        } else {
            libmimalloc_sys::mi_realloc_aligned(p as *mut std::ffi::c_void, new_size, l.align()) as *mut u8
        }
    }
}

/// `mi_option_page_reclaim_on_free` in mimalloc 3's `mi_option_t`.
#[cfg(all(feature = "mimalloc-allocator", not(feature = "leak-count")))]
const MI_OPTION_PAGE_RECLAIM_ON_FREE: std::ffi::c_int = 35;

/// Let a thread that frees into a full page another thread has given up take the page over, so that
/// the rest of the page's frees need no atomic operation (values are often freed by another thread
/// than the one that made them). `MIMALLOC_PAGE_RECLAIM_ON_FREE` still wins.
pub(crate) fn configure_allocator() {
    #[cfg(all(feature = "mimalloc-allocator", not(feature = "leak-count")))]
    // SAFETY: sets the default of an option; does not allocate.
    unsafe {
        mi_option_set_default(MI_OPTION_PAGE_RECLAIM_ON_FREE, 1);
        out_of_memory::report();
    }
}

#[cfg(all(feature = "mimalloc-allocator", not(feature = "leak-count")))]
mod out_of_memory;

/// A new block for a heap object, aligned to 8 at most. Under mimalloc a small one is taken straight
/// from its small-block entry point, without the layers `std::alloc::alloc` goes through. Null when
/// memory is out.
///
/// # Safety
/// As `std::alloc::alloc`.
#[inline(always)]
pub(crate) unsafe fn alloc_object(layout: std::alloc::Layout) -> *mut u8 {
    debug_assert!(layout.align() <= 8);
    #[cfg(all(feature = "mimalloc-allocator", not(feature = "leak-count")))]
    if layout.size() <= MI_SMALL_SIZE_MAX {
        return mi_malloc_small(layout.size()).cast();
    }
    std::alloc::alloc(layout)
}

/// [`alloc_object`] with the block zeroed.
///
/// # Safety
/// As `std::alloc::alloc_zeroed`.
#[inline(always)]
pub(crate) unsafe fn alloc_object_zeroed(layout: std::alloc::Layout) -> *mut u8 {
    debug_assert!(layout.align() <= 8);
    #[cfg(all(feature = "mimalloc-allocator", not(feature = "leak-count")))]
    if layout.size() <= MI_SMALL_SIZE_MAX {
        return mi_zalloc_small(layout.size()).cast();
    }
    std::alloc::alloc_zeroed(layout)
}

#[cfg(all(feature = "mimalloc-allocator", not(feature = "leak-count")))]
const MI_SMALL_SIZE_MAX: usize = 128 * std::mem::size_of::<*const u8>();

#[cfg(all(feature = "mimalloc-allocator", not(feature = "leak-count")))]
extern "C" {
    fn mi_malloc_small(size: usize) -> *mut std::ffi::c_void;
    fn mi_zalloc_small(size: usize) -> *mut std::ffi::c_void;
    fn mi_option_set_default(option: std::ffi::c_int, value: std::ffi::c_long);
}

#[cfg(feature = "leak-count")]
pub mod leak_count;
#[cfg(feature = "leak-count")]
#[global_allocator]
static GLOBAL: leak_count::CountingAlloc = leak_count::CountingAlloc;

pub mod array;
pub mod elem_read;
pub mod async_rt;
pub mod compiled_cache;
pub mod copy_memo;
pub mod csv;
pub mod decode;
mod deep;
mod side_stack;
pub mod entry_once;
pub mod env;
pub mod fault;
pub mod ffi;
pub mod frozen;
pub mod fs;
mod glob_walk;
pub mod http;
mod http_request;
mod http_serve;
pub mod io;
pub mod jq;
pub mod json;
mod json_serialize;
pub mod json_held;
pub mod json_typed;
mod keyset;
pub mod map;
mod map_order;
pub mod narrow;
pub mod narrow_records;
pub mod view;
pub mod math;
pub mod memory;
pub mod net;
pub mod number;
pub mod pair;
pub mod path;
pub mod shared;
pub mod sort_columns;
mod stack_guard;
pub mod process;
pub mod sealed;
pub mod shape;
pub mod sumnode;
pub mod server;
pub mod signal;
pub mod stream;
pub mod string;
pub mod tagged;
pub mod template;
pub mod thread_cache;
pub mod typed_decode;
pub mod time;
pub mod transfer;
pub mod tty;
pub mod bignum;
pub mod crypto;
pub mod encoding;
pub mod decimal;
pub mod os;
pub mod random;
pub mod regex;
pub mod repr_verify;
pub mod url;
pub mod yaml;

#[cfg(all(test, feature = "mimalloc-allocator", not(feature = "leak-count")))]
mod allocator_option_tests {
    /// The option is a bare index, which another mimalloc version would give to another option.
    #[test]
    fn the_option_index_is_still_page_reclaim_on_free() {
        extern "C" {
            fn mi_option_get(option: std::ffi::c_int) -> std::ffi::c_long;
        }
        if std::env::var_os("MIMALLOC_PAGE_RECLAIM_ON_FREE").is_some() {
            return;
        }
        super::configure_allocator();
        // SAFETY: reads options.
        unsafe {
            assert_eq!(mi_option_get(super::MI_OPTION_PAGE_RECLAIM_ON_FREE), 1);
            // `page_full_retain`, the option after it, by its default.
            assert_eq!(mi_option_get(super::MI_OPTION_PAGE_RECLAIM_ON_FREE + 1), 2);
        }
    }
}
