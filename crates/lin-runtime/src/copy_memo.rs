//! The values a conversion has copied so far, so that a value reached twice is copied once and a
//! value that contains itself ends. One table per thread, alive for the outermost conversion.
//!
//! A key is the source value and the layout it is copied into. A copy is entered before its
//! children are filled. The table holds no references.

use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::hash::{BuildHasherDefault, Hasher};

/// Multiplicative mixing of the two addresses of a key.
#[derive(Default)]
struct Addresses(u64);

impl Hasher for Addresses {
    fn finish(&self) -> u64 {
        self.0
    }
    fn write(&mut self, bytes: &[u8]) {
        bytes.iter().for_each(|byte| self.write_usize(*byte as usize));
    }
    fn write_usize(&mut self, value: usize) {
        self.0 = (self.0.rotate_left(26) ^ value as u64).wrapping_mul(0x9e37_79b9_7f4a_7c15);
    }
}

type Copies = HashMap<(usize, usize), usize, BuildHasherDefault<Addresses>>;

/// A table no larger than this is emptied and kept for the next conversion.
const KEPT_CAPACITY: usize = 256;

thread_local! {
    static DEPTH: Cell<u32> = const { Cell::new(0) };
    static COPIES: RefCell<Option<Copies>> = const { RefCell::new(None) };
}

#[no_mangle]
pub extern "C" fn lin_copy_begin() {
    DEPTH.with(|depth| depth.set(depth.get() + 1));
}

#[no_mangle]
pub extern "C" fn lin_copy_end() {
    let depth = DEPTH.with(|depth| {
        let left = depth.get().saturating_sub(1);
        depth.set(left);
        left
    });
    if depth == 0 {
        COPIES.with(|copies| {
            let mut copies = copies.borrow_mut();
            match copies.as_mut() {
                Some(table) if table.capacity() <= KEPT_CAPACITY => table.clear(),
                _ => *copies = None,
            }
        });
    }
}

/// The copy of `source` into `layout`, borrowed, or null.
#[no_mangle]
pub extern "C" fn lin_copy_memo_find(source: *const u8, layout: *const u8) -> *mut u8 {
    COPIES.with(|copies| {
        copies
            .borrow()
            .as_ref()
            .and_then(|copies| copies.get(&(source as usize, layout as usize)))
            .map_or(std::ptr::null_mut(), |copy| *copy as *mut u8)
    })
}

#[no_mangle]
pub extern "C" fn lin_copy_memo_put(source: *const u8, layout: *const u8, copy: *mut u8) {
    COPIES.with(|copies| {
        copies.borrow_mut().get_or_insert_with(Copies::default).insert((source as usize, layout as usize), copy as usize);
    });
}

/// Drops the table of a conversion that a fault unwound out of.
pub(crate) fn reset() {
    DEPTH.with(|depth| depth.set(0));
    COPIES.with(|copies| copies.borrow_mut().take());
}
