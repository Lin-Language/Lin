//! Removing a key from a map's insertion-order list.
//!
//! A map that has never had a key removed from the middle of a long list holds a plain list: the
//! entries are `order[0..len]`. The first such removal gives the list a [`Side`] header before its
//! keys. Removals are then linear as before until they have moved enough entries to have paid for an
//! index from table slot to list position; with the index a removal leaves a hole and moves nothing.
//! A read past the first hole closes all the holes up and drops the index. When that happens with
//! only a few holes made, the next index is built twice as late, so a program that alternates a
//! removal and a full walk comes to do what it did with a plain list.
//!
//! `order[0]` and the last position in use are never holes. A read below the first hole changes
//! nothing, so an early-exit walk is not charged for holes further on.

use std::alloc::{alloc, alloc_zeroed, dealloc, Layout};
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::Mutex;

use crate::map::{
    alloc_order, find_slot_string, hash_string_key, order_layout, LinMap, AUX_HOLES, AUX_SIDE, AUX_UNSIGNED,
};
use crate::string::LinString;

/// Lists shorter than this are always moved: it is at most a few kilobytes.
const SIDE_MIN: u32 = 2048;
/// Entries moved per entry of the map before the index is built.
const RENT: u64 = if cfg!(test) { 16 } else { 64 };
/// A removal this close to the front moves the entries before it, so that no hole is left where an
/// early-exit walk would reach it.
const NEAR_FRONT: u32 = 32;

/// Holes a reader must find for the index to have been worth building.
const REPAID: u32 = 64;

const NO_HOLE: u32 = u32::MAX;

/// The header before the keys. Positions are counted from the first key of the allocation, so they
/// do not change when entries leave the front.
#[repr(C)]
struct Side {
    /// Keys the allocation has room for.
    cap: u32,
    /// One past the last position in use.
    used: u32,
    first_hole: AtomicU32,
    holes: u32,
    /// Positions below this are in `index`.
    synced: u32,
    /// The table size `index` was made for, or 0 when there is no index.
    index_cap: u32,
    /// Entries moved by removals since the holes were last closed up for a reader.
    moved: u64,
    /// How many times running a reader closed up too few holes to have repaid the index.
    wasted: u32,
    /// List position of the key in each table slot.
    index: *mut u32,
    /// One bit for each of `cap` positions, set for a hole.
    gaps: *mut u64,
}

/// Where a key that is being removed stands in the list.
pub(crate) enum At {
    Plain,
    Side(u32),
}

fn side_layout(cap: u32) -> Layout {
    let bytes = std::mem::size_of::<Side>() + cap as usize * 8;
    unsafe { Layout::from_size_align_unchecked(bytes, 8) }
}

fn index_layout(cap: u32) -> Layout {
    unsafe { Layout::from_size_align_unchecked(cap as usize * 4, 4) }
}

fn gaps_layout(cap: u32) -> Layout {
    unsafe { Layout::from_size_align_unchecked((cap as usize).div_ceil(64) * 8, 8) }
}

#[inline(always)]
pub(crate) unsafe fn has_side(map: *const LinMap) -> bool {
    (*map).aux_bits() & AUX_SIDE != 0
}

#[inline(always)]
unsafe fn skip(map: *const LinMap) -> u32 {
    (*map).order_skip()
}

unsafe fn side_of(map: *const LinMap) -> *mut Side {
    ((*map).order.sub(skip(map) as usize) as *mut Side).sub(1)
}

unsafe fn keys_of(side: *mut Side) -> *mut u64 {
    side.add(1) as *mut u64
}

unsafe fn set_skip(map: *mut LinMap, side: *mut Side, skip: u32) {
    let aux = (*map).aux.get_mut();
    *aux = *aux & (AUX_UNSIGNED | AUX_SIDE | AUX_HOLES) | skip;
    (*map).order = keys_of(side).add(skip as usize);
}

unsafe fn is_gap(side: *const Side, at: u32) -> bool {
    (*side).holes != 0 && *(*side).gaps.add(at as usize / 64) >> (at % 64) & 1 != 0
}

unsafe fn flip_gap(side: *mut Side, at: u32) {
    *(*side).gaps.add(at as usize / 64) ^= 1 << (at % 64);
}

/// Record the first hole, and in the map's flag that there is one.
unsafe fn set_first_hole(map: *mut LinMap, side: *mut Side, at: u32) {
    (*side).first_hole.store(at, Ordering::Relaxed);
    if at == NO_HOLE {
        *(*map).aux.get_mut() &= !AUX_HOLES;
    } else {
        *(*map).aux.get_mut() |= AUX_HOLES;
    }
}

unsafe fn alloc_side(cap: u32) -> *mut Side {
    let side = alloc(side_layout(cap)) as *mut Side;
    side.write(Side {
        cap,
        used: 0,
        first_hole: AtomicU32::new(NO_HOLE),
        holes: 0,
        synced: 0,
        index_cap: 0,
        moved: 0,
        wasted: 0,
        index: std::ptr::null_mut(),
        gaps: std::ptr::null_mut(),
    });
    side
}

unsafe fn drop_index(side: *mut Side) {
    if (*side).index_cap != 0 {
        dealloc((*side).index as *mut u8, index_layout((*side).index_cap));
        (*side).index_cap = 0;
    }
    if !(*side).gaps.is_null() {
        dealloc((*side).gaps as *mut u8, gaps_layout((*side).cap));
        (*side).gaps = std::ptr::null_mut();
    }
    (*side).synced = 0;
}

unsafe fn free_side(side: *mut Side) {
    drop_index(side);
    dealloc(side as *mut u8, side_layout((*side).cap));
}

/// Free the list of a map that has a header.
pub(crate) unsafe fn free(map: *mut LinMap) {
    free_side(side_of(map));
}

/// Move the keys at `from..used` that are not holes down to `to`, and forget every hole.
unsafe fn close_up(side: *mut Side, from: u32, mut to: u32) {
    let keys = keys_of(side);
    for at in from..(*side).used {
        if !is_gap(side, at) {
            *keys.add(to as usize) = *keys.add(at as usize);
            to += 1;
        }
    }
    (*side).used = to;
    if (*side).holes != 0 {
        std::ptr::write_bytes((*side).gaps, 0, (*side).cap.div_ceil(64) as usize);
        (*side).holes = 0;
    }
}

#[inline(always)]
pub(crate) unsafe fn has_holes(map: *const LinMap) -> bool {
    (*map).aux.load(Ordering::Acquire) & AUX_HOLES != 0
}

/// The `i`th key of a map with holes.
#[cold]
#[inline(never)]
pub(crate) unsafe fn settled_key(map: *const LinMap, i: usize) -> u64 {
    settle(map, i + 1);
    *(*map).order.add(i)
}

/// Positions `0..upto` of a map with holes are about to be read.
///
/// Maps are read from several threads at once only while none of them writes, so the holes are
/// closed under a lock, moving nothing below the first of them.
#[inline(never)]
pub(crate) unsafe fn settle(map: *const LinMap, upto: usize) {
    static LOCK: Mutex<()> = Mutex::new(());
    let side = side_of(map);
    let from = skip(map);
    let settled = || {
        let first = (*side).first_hole.load(Ordering::Acquire);
        first == NO_HOLE || upto <= (first - from) as usize
    };
    if settled() {
        return;
    }
    let _lock = LOCK.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
    if settled() {
        return;
    }
    let first = (*side).first_hole.load(Ordering::Relaxed);
    (*side).wasted = if (*side).holes < REPAID { ((*side).wasted + 1).min(16) } else { 0 };
    close_up(side, first, first);
    drop_index(side);
    (*side).moved = 0;
    (*side).first_hole.store(NO_HOLE, Ordering::Release);
    (*map).aux.fetch_and(!AUX_HOLES, Ordering::Release);
}

/// Append `key` to the list of a map with a header.
pub(crate) unsafe fn push(map: *mut LinMap, key: u64) {
    let mut side = side_of(map);
    if (*side).used == (*side).cap {
        side = make_room(map, side);
    }
    *keys_of(side).add((*side).used as usize) = key;
    (*side).used += 1;
}

/// Close up the free positions when they are a quarter of the list or more, else double it.
unsafe fn make_room(map: *mut LinMap, side: *mut Side) -> *mut Side {
    let (cap, from) = ((*side).cap, skip(map));
    if from + (*side).holes >= cap / 4 && from + (*side).holes > 0 {
        close_up(side, from, 0);
        set_first_hole(map, side, NO_HOLE);
        (*side).synced = 0;
        set_skip(map, side, 0);
        return side;
    }
    let larger = alloc_side(cap * 2);
    std::ptr::copy_nonoverlapping(keys_of(side), keys_of(larger), (*side).used as usize);
    (*larger).used = (*side).used;
    (*larger).first_hole.store((*side).first_hole.load(Ordering::Relaxed), Ordering::Relaxed);
    (*larger).holes = (*side).holes;
    (*larger).synced = (*side).synced;
    (*larger).moved = (*side).moved;
    (*larger).wasted = (*side).wasted;
    (*larger).index_cap = (*side).index_cap;
    (*larger).index = (*side).index;
    (*side).index_cap = 0;
    if !(*side).gaps.is_null() {
        (*larger).gaps = alloc_zeroed(gaps_layout((*larger).cap)) as *mut u64;
        std::ptr::copy_nonoverlapping((*side).gaps, (*larger).gaps, cap.div_ceil(64) as usize);
    }
    free_side(side);
    set_skip(map, larger, from);
    larger
}

/// Give a plain list a header.
unsafe fn add_side(map: *mut LinMap) {
    let (len, from) = ((*map).len, skip(map));
    let total = (*map).cap_order + from;
    let side = alloc_side(total);
    let base = (*map).order.sub(from as usize);
    std::ptr::copy_nonoverlapping((*map).order, keys_of(side).add(from as usize), len as usize);
    dealloc(base as *mut u8, order_layout(total));
    (*side).used = from + len;
    // No insert writes past a `cap_order` of 0 without asking for room first.
    (*map).cap_order = 0;
    *(*map).aux.get_mut() |= AUX_SIDE;
    set_skip(map, side, from);
}

/// Replace the header and keys of an empty map with a plain list.
unsafe fn drop_side(map: *mut LinMap) {
    let side = side_of(map);
    let cap = (*side).cap;
    free_side(side);
    (*map).order = alloc_order(cap);
    (*map).cap_order = cap;
    *(*map).aux.get_mut() &= AUX_UNSIGNED;
}

unsafe fn slot_of(map: *const LinMap, key: u64) -> usize {
    let key = key as *const LinString;
    find_slot_string(map, key, hash_string_key(key))
}

/// Put every key of the list into the index.
unsafe fn sync_index(map: *mut LinMap, side: *mut Side) {
    if (*side).index_cap != (*map).cap {
        if (*side).index_cap != 0 {
            dealloc((*side).index as *mut u8, index_layout((*side).index_cap));
        }
        (*side).index_cap = (*map).cap;
        (*side).index = alloc_zeroed(index_layout((*map).cap)) as *mut u32;
        (*side).synced = 0;
        if (*side).gaps.is_null() {
            (*side).gaps = alloc_zeroed(gaps_layout((*side).cap)) as *mut u64;
        }
    }
    for at in (*side).synced.max(skip(map))..(*side).used {
        if !is_gap(side, at) {
            *(*side).index.add(slot_of(map, *keys_of(side).add(at as usize))) = at;
        }
    }
    (*side).synced = (*side).used;
}

/// Where `key`, held in table slot `slot`, stands. Called before the table is changed.
pub(crate) unsafe fn locate(map: *mut LinMap, key: u64, slot: usize) -> At {
    let len = (*map).len;
    if !has_side(map) {
        if len < SIDE_MIN || *(*map).order == key || *(*map).order.add(len as usize - 1) == key {
            return At::Plain;
        }
        add_side(map);
    }
    let side = side_of(map);
    let from = skip(map);
    if *(*map).order == key {
        return At::Side(from);
    }
    if *keys_of(side).add((*side).used as usize - 1) == key {
        return At::Side((*side).used - 1);
    }
    if (*side).index_cap == (*map).cap || (*side).holes != 0 || (*side).moved > (RENT * len as u64) << (*side).wasted {
        sync_index(map, side);
        return At::Side(*(*side).index.add(slot));
    }
    let keys = std::slice::from_raw_parts((*map).order, len as usize);
    At::Side(from + position_of(keys, key).unwrap_unchecked() as u32)
}

/// The entry in table slot `from` is moving to slot `to`.
#[inline]
pub(crate) unsafe fn slot_moved(map: *const LinMap, from: usize, to: usize) {
    let side = side_of(map);
    if (*side).index_cap == (*map).cap {
        *(*side).index.add(to) = *(*side).index.add(from);
    }
}

/// Take `key` out of the list, keeping the order of the rest. The table no longer holds it, and
/// `len` still counts it.
pub(crate) unsafe fn remove(map: *mut LinMap, key: u64, at: At) {
    match at {
        At::Plain => remove_plain(map, key),
        At::Side(at) => {
            remove_at(map, at);
            (*map).len -= 1;
            if (*map).len == 0 {
                drop_side(map);
            }
        }
    }
}

unsafe fn remove_at(map: *mut LinMap, at: u32) {
    let side = side_of(map);
    let keys = keys_of(side);
    let mut from = skip(map);
    let indexed = (*side).index_cap == (*map).cap;
    if at == from {
        from += 1;
        while from < (*side).used && is_gap(side, from) {
            flip_gap(side, from);
            (*side).holes -= 1;
            from += 1;
        }
        set_skip(map, side, from);
    } else if at == (*side).used - 1 {
        (*side).used -= 1;
        while is_gap(side, (*side).used - 1) {
            flip_gap(side, (*side).used - 1);
            (*side).holes -= 1;
            (*side).used -= 1;
        }
        (*side).synced = (*side).synced.min((*side).used);
    } else if !indexed {
        // No holes without an index: move the shorter side.
        let rel = at - from;
        let after = (*side).used - at - 1;
        if rel < after {
            std::ptr::copy(keys.add(from as usize), keys.add(from as usize + 1), rel as usize);
            set_skip(map, side, from + 1);
        } else {
            std::ptr::copy(keys.add(at as usize + 1), keys.add(at as usize), after as usize);
            (*side).used -= 1;
        }
        (*side).moved += rel.min(after) as u64;
    } else if at - from <= NEAR_FRONT && at < (*side).first_hole.load(Ordering::Relaxed) {
        std::ptr::copy(keys.add(from as usize), keys.add(from as usize + 1), (at - from) as usize);
        set_skip(map, side, from + 1);
        for moved in from + 1..=at {
            *(*side).index.add(slot_of(map, *keys.add(moved as usize))) = moved;
        }
    } else {
        flip_gap(side, at);
        (*side).holes += 1;
        if at < (*side).first_hole.load(Ordering::Relaxed) {
            set_first_hole(map, side, at);
        }
    }
    let first = (*side).first_hole.load(Ordering::Relaxed);
    if first != NO_HOLE && ((*side).holes == 0 || first < skip(map)) {
        let next = if (*side).holes == 0 { NO_HOLE } else { next_gap(side, skip(map)) };
        set_first_hole(map, side, next);
    }
}

/// The first hole at or after `from`; there is one.
unsafe fn next_gap(side: *const Side, from: u32) -> u32 {
    let mut word = from as usize / 64;
    let mut bits = *(*side).gaps.add(word) & (!0 << (from % 64));
    while bits == 0 {
        word += 1;
        bits = *(*side).gaps.add(word);
    }
    word as u32 * 64 + bits.trailing_zeros()
}

/// Take `key` out of a plain list by moving the shorter side of it over the key, so that removing
/// from either end moves nothing.
unsafe fn remove_plain(map: *mut LinMap, key: u64) {
    let len = (*map).len as usize;
    let order = (*map).order;
    let keys = std::slice::from_raw_parts(order, len);
    let Some(at) = position_of(keys, key) else { return };
    if at < len / 2 {
        std::ptr::copy(order, order.add(1), at);
        (*map).order = order.add(1);
        (*map).cap_order -= 1;
        *(*map).aux.get_mut() += 1;
    } else {
        std::ptr::copy(order.add(at + 1), order.add(at), len - at - 1);
    }
    (*map).len -= 1;
    if (*map).len == 0 {
        let skip = skip(map);
        (*map).order = (*map).order.sub(skip as usize);
        (*map).cap_order += skip;
        *(*map).aux.get_mut() &= AUX_UNSIGNED;
    }
}

/// The index of `key` in `keys`.
fn position_of(keys: &[u64], key: u64) -> Option<usize> {
    #[cfg(target_arch = "x86_64")]
    if std::arch::is_x86_feature_detected!("avx2") {
        return unsafe { position_of_avx2(keys, key) };
    }
    position_by_blocks(keys, key)
}

#[cfg(target_arch = "x86_64")]
#[target_feature(enable = "avx2")]
unsafe fn position_of_avx2(keys: &[u64], key: u64) -> Option<usize> {
    position_by_blocks(keys, key)
}

/// A block is tested whole, without an exit inside it, so that the comparisons are vectorised.
#[inline(always)]
fn position_by_blocks(keys: &[u64], key: u64) -> Option<usize> {
    const BLOCK: usize = 16;
    let mut blocks = keys.chunks_exact(BLOCK);
    let before = blocks.by_ref().position(|block| block.iter().fold(false, |found, &k| found | (k == key)));
    let start = before.map_or(keys.len() - keys.len() % BLOCK, |b| b * BLOCK);
    keys[start..].iter().position(|&k| k == key).map(|i| start + i)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::map::{
        lin_map_alloc, lin_map_has, lin_map_key_str_at, lin_map_key_str_borrow, lin_map_merge, lin_map_omit_key,
        lin_map_release, lin_map_set, KEY_KIND_STRING,
    };
    use crate::string::{lin_string_from_bytes, lin_string_release};
    use crate::tagged::{TaggedVal, TAG_INT32};

    #[test]
    fn a_key_is_found_in_every_place_of_the_order_list() {
        for len in [0u64, 1, 15, 16, 17, 40, 64] {
            let keys: Vec<u64> = (0..len).map(|k| k * 8).collect();
            for (at, &key) in keys.iter().enumerate() {
                assert_eq!(position_of(&keys, key), Some(at));
                assert_eq!(position_by_blocks(&keys, key), Some(at));
            }
            assert_eq!(position_of(&keys, len * 8), None);
        }
    }

    struct Random(u64);

    impl Random {
        fn below(&mut self, n: usize) -> usize {
            self.0 = self.0.wrapping_mul(6364136223846793005).wrapping_add(1);
            (self.0 >> 33) as usize % n
        }
    }

    unsafe fn string(n: usize) -> *mut LinString {
        let text = format!("k{n}");
        lin_string_from_bytes(text.as_ptr(), text.len())
    }

    /// `map = map.omit([key])` of a map nothing else holds, which keeps the map.
    unsafe fn omit(map: *mut LinMap, key: *const LinString) -> *mut LinMap {
        let next = lin_map_omit_key(map, key, 1, std::ptr::null());
        assert_eq!(next, map);
        lin_map_release(map);
        next
    }

    unsafe fn text_at(map: *mut LinMap, at: usize) -> String {
        let key = lin_map_key_str_at(map, at as i64);
        let text = (*key).as_str().to_string();
        lin_string_release(key);
        text
    }

    unsafe fn check(map: *mut LinMap, model: &[usize]) {
        assert_eq!((*map).len as usize, model.len());
        for (at, n) in model.iter().enumerate() {
            assert_eq!(text_at(map, at), format!("k{n}"), "position {at}");
        }
    }

    /// Run with ThreadSanitizer, under both refcount builds: several readers close up the holes of
    /// one frozen map at once.
    #[test]
    fn threads_may_read_a_map_with_holes_at_once() {
        unsafe {
            let size = 5_000;
            let value = TaggedVal { tag: TAG_INT32, _pad: [0; 7], payload: 7 };
            let mut random = Random(9);
            for _ in 0..20 {
                let mut map = lin_map_alloc(0, KEY_KIND_STRING);
                let mut model: Vec<usize> = (0..size).collect();
                for n in 0..size {
                    let key = string(n);
                    lin_map_set(map, key, &value);
                    lin_string_release(key);
                }
                for _ in 0..600 {
                    let n = model.remove(1 + random.below(model.len() - 2));
                    let key = string(n);
                    map = omit(map, key);
                    lin_string_release(key);
                }
                assert!((*side_of(map)).holes > 0);
                crate::frozen::freeze_map(map);
                let shared = map as usize;
                let start = std::sync::Barrier::new(8);
                std::thread::scope(|scope| {
                    for reader in 0..8 {
                        let (model, start) = (&model, &start);
                        scope.spawn(move || {
                            let map = shared as *mut LinMap;
                            start.wait();
                            assert!(!(*map).key_unsigned());
                            let name = |at: usize| (*(lin_map_key_str_borrow(map, at as i64))).as_str();
                            match reader % 4 {
                                0 => {
                                    for (at, n) in model.iter().enumerate() {
                                        assert_eq!(name(at), format!("k{n}"));
                                    }
                                }
                                1 => {
                                    for _ in 0..100 {
                                        assert_eq!(name(0), format!("k{}", model[0]));
                                    }
                                    assert_eq!(name(model.len() - 1), format!("k{}", model[model.len() - 1]));
                                }
                                2 => {
                                    let copy = lin_map_alloc(0, KEY_KIND_STRING);
                                    lin_map_merge(copy, map);
                                    check(copy, model);
                                    lin_map_release(copy);
                                }
                                _ => {
                                    for &n in model.iter().step_by(7) {
                                        let key = string(n);
                                        assert_eq!(lin_map_has(map, key), 1);
                                        lin_string_release(key);
                                    }
                                }
                            }
                        });
                    }
                });
            }
        }
    }

    #[test]
    fn random_removals_match_a_list() {
        unsafe {
            for (seed, size, walk_every) in [(1, 3000, 0), (2, 5000, 700), (3, 9000, 5000), (4, 2100, 40)] {
                let mut random = Random(seed);
                let mut map = lin_map_alloc(0, KEY_KIND_STRING);
                let mut model: Vec<usize> = Vec::new();
                let strings: Vec<*mut LinString> = (0..size * 2).map(|n| string(n)).collect();
                let value = TaggedVal { tag: TAG_INT32, _pad: [0; 7], payload: 7 };
                let set = |map: *mut LinMap, model: &mut Vec<usize>, n: usize| {
                    lin_map_set(map, strings[n], &value);
                    if !model.contains(&n) {
                        model.push(n);
                    }
                };
                for n in 0..size {
                    set(map, &mut model, n);
                }
                let mut holed = 0;
                for step in 0..40_000 {
                    holed += usize::from(has_side(map) && (*side_of(map)).holes > 0);
                    let chosen = random.below(100);
                    if chosen < 45 && !model.is_empty() {
                        let at = match random.below(20) {
                            0 => 0,
                            1 => model.len() - 1,
                            2 | 3 => random.below(model.len().min(50)),
                            _ => random.below(model.len()),
                        };
                        let n = model.remove(at);
                        map = omit(map, strings[n]);
                        assert_eq!(lin_map_has(map, strings[n]), 0);
                    } else if chosen < 90 {
                        set(map, &mut model, random.below(size * 2));
                    } else if !model.is_empty() {
                        let at = random.below(model.len().min(40));
                        assert_eq!(text_at(map, at), format!("k{}", model[at]));
                    }
                    if walk_every != 0 && step % walk_every == 0 {
                        check(map, &model);
                        let copy = lin_map_alloc(0, KEY_KIND_STRING);
                        lin_map_merge(copy, map);
                        check(copy, &model);
                        lin_map_release(copy);
                    }
                }
                assert!(walk_every == 40 || holed > 1000, "{seed}: {holed}");
                check(map, &model);
                while !model.is_empty() {
                    let n = model.remove(random.below(model.len()));
                    map = omit(map, strings[n]);
                }
                check(map, &model);
                for n in 0..size {
                    set(map, &mut model, n);
                }
                check(map, &model);
                lin_map_release(map);
                for key in strings {
                    lin_string_release(key);
                }
            }
        }
    }
}
