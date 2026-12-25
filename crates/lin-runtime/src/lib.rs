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

/// mimalloc asks for huge pages over its whole arena, which rounds a small heap up to 2 MB pages.
/// This hands it a first arena that asks for them only above `SMALL_HEAP`. It must run before the
/// first allocation; if the mapping fails, mimalloc reserves its own as usual.
#[cfg(all(target_os = "linux", feature = "mimalloc-allocator", not(feature = "leak-count")))]
pub(crate) fn reserve_small_heap() {
    const HUGE_PAGE: usize = 2 << 20;
    const SMALL_HEAP: usize = 16 << 20;
    // With 1 GiB, mimalloc's own size, eight allocating threads took half as much CPU again.
    const ARENA: usize = 256 << 20;
    extern "C" {
        fn mi_manage_os_memory_ex(
            start: *mut libc::c_void,
            size: usize,
            is_committed: bool,
            is_pinned: bool,
            is_zero: bool,
            numa_node: libc::c_int,
            exclusive: bool,
            arena_id: *mut *mut libc::c_void,
        ) -> bool;
    }
    unsafe {
        let mapped = libc::mmap(
            std::ptr::null_mut(),
            ARENA + HUGE_PAGE,
            libc::PROT_READ | libc::PROT_WRITE,
            libc::MAP_PRIVATE | libc::MAP_ANONYMOUS | libc::MAP_NORESERVE,
            -1,
            0,
        );
        if mapped == libc::MAP_FAILED {
            return;
        }
        let mapped = mapped.cast::<u8>();
        let start = mapped.add(mapped.align_offset(HUGE_PAGE));
        libc::madvise(start.add(SMALL_HEAP).cast(), ARENA - SMALL_HEAP, libc::MADV_HUGEPAGE);
        mi_manage_os_memory_ex(start.cast(), ARENA, true, false, true, -1, false, std::ptr::null_mut());
    }
}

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
pub mod http;
pub mod io;
pub mod jq;
pub mod json;
mod json_serialize;
pub mod json_held;
pub mod json_typed;
mod keyset;
pub mod map;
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
pub mod decimal;
pub mod os;
pub mod random;
pub mod regex;
pub mod repr_verify;
pub mod url;
pub mod yaml;
