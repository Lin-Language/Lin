use std::alloc::{alloc_zeroed, dealloc, Layout};
use std::cell::RefCell;
use std::collections::HashMap;
use crate::tagged::{TaggedVal, TAG_NULL, TAG_BOOL, TAG_INT32, TAG_INT64, TAG_FLOAT64, TAG_STR, TAG_FLOAT32, TAG_ARRAY, TAG_MAP};

/// Runtime string representation: reference-counted, UTF-8.
/// Layout: refcount (u32) | len (u32) | hash (u64) | data ([u8; len])
///
/// `hash` stores the cached FNV-1a hash of the string bytes (the same value `lin_map_get_into`
/// needs). A zero `hash` means "not yet computed"; on first use the hash is computed and
/// stored. Immortal string literals (emitted by codegen as constant globals) have their hash
/// precomputed at compile time into the constant struct. Because immortal strings are immutable
/// and live for the entire program run the hash is trivially stable. For heap strings the field
/// starts zeroed (from `lin_string_alloc`'s `alloc_zeroed`) and is written at most once.
///
/// ABI NOTE: the header is now 16 bytes (refcount@0, len@4, pad@6 (to align hash), hash@8,
/// data@16). All codegen that reads LinString fields must use these offsets.
#[repr(C)]
pub struct LinString {
    pub refcount: u32,
    pub len: u32,
    pub hash: u64,   // `lin_common::hash::hash_word` of data (multiply-fold, ASCII state in bits 48-49); 0 = not yet computed
    pub data: [u8; 0],
}

/// Refcount sentinel for *immortal* (interned) string literals.
///
/// String literals are compile-time constants; we allocate one shared `LinString` per distinct
/// literal for the whole program run (a rodata constant, see `compile_string_lit`) instead of re-allocating on every
/// evaluation. To keep that shared box alive under arbitrary retain/release traffic without a
/// layout change (the `LinString` layout is pinned by codegen — refcount:u32, len:u32, data), we
/// mark it immortal by setting its refcount into the top of the u32 range.
///
/// SAFETY CONTRACT (sound under real OS-thread concurrency — async is genuine threading, ADR-041):
///   * `lin_string_release` returns early (before the underflow `debug_assert!` and before
///     decrementing) when `refcount >= IMMORTAL_RC`, so an interned literal is never freed even
///     when a container that holds it is dropped.
///   * Every refcount *increment* path that touches a `LinString` (`lin_rc_retain`,
///     `retain_tagged_payload`, the raw `(*key).refcount += 1` sites in object.rs) is funneled
///     through `lin_string_inc_ref`, which leaves an immortal string's refcount unchanged. So
///     retains can never push it past `u32::MAX`, and a balanced retain/release pair is a double
///     no-op — provably overflow-free regardless of how many containers borrow the literal.
/// The threshold sits halfway up the u32 range: an ordinary heap string would need 2^31 live
/// owners to reach it, which is impossible (each owner is a distinct pointer into a far smaller
/// address space), so a normal string can never be mistaken for immortal.
pub const IMMORTAL_RC: u32 = 0x8000_0000;

/// Retain the count at `$p`. The shared runtime goes through `rc_retain_raw`; the plain runtime spells
/// out the plain increment, with no shared-count test.
#[cfg(feature = "shared-rc")]
macro_rules! rc_inc {
    ($p:expr) => {
        crate::string::rc_retain_raw($p)
    };
}

#[cfg(not(feature = "shared-rc"))]
macro_rules! rc_inc {
    ($p:expr) => {{
        let p = $p;
        if *p < crate::string::IMMORTAL_RC {
            *p += 1;
        }
    }};
}

/// Release the count at `$p`; run `$body` when it was the last reference (see [`rc_inc`]).
#[cfg(feature = "shared-rc")]
macro_rules! rc_dec_then {
    ($p:expr, $body:block) => {
        if crate::string::rc_release_raw($p) $body
    };
}

#[cfg(not(feature = "shared-rc"))]
macro_rules! rc_dec_then {
    ($p:expr, $body:block) => {{
        let p = $p;
        if *p < crate::string::IMMORTAL_RC {
            *p -= 1;
            if *p == 0 $body
        }
    }};
}
pub(crate) use {rc_dec_then, rc_inc};

/// Refcount words with the sign bit set are not plain. Exactly `IMMORTAL_RC` is frozen (never
/// changed); `SHARED_FLAG | count` is a value reachable from a module global, whose count is changed
/// atomically (`rc_retain_raw`, `rc_release_raw`). A plain count is positive, so the hot path of every
/// retain and release is a single signed test. Shared counts exist only in the `shared-rc` runtime
/// flavour (`lin-runtime-shared`, linked into programs that spawn threads); the plain flavour never
/// sees one and keeps the single immortal test.
pub const SHARED_FLAG: u32 = 0xC000_0000;

/// Read the refcount word at `rc`. Another thread may be changing a shared word with a CAS, so the shared
/// runtime reads it atomically; the plain runtime has no concurrent writers.
#[cfg(feature = "shared-rc")]
#[inline(always)]
pub unsafe fn rc_peek(rc: *const u32) -> u32 {
    std::sync::atomic::AtomicU32::from_ptr(rc as *mut u32).load(std::sync::atomic::Ordering::Relaxed)
}

#[cfg(not(feature = "shared-rc"))]
#[inline(always)]
pub unsafe fn rc_peek(rc: *const u32) -> u32 {
    *rc
}

/// Retain through the refcount word at `rc`: plain for a positive count, atomic for a shared value,
/// untouched for an immortal one.
#[cfg(feature = "shared-rc")]
#[inline(always)]
pub unsafe fn rc_retain_raw(rc: *mut u32) {
    let v = rc_peek(rc);
    if (v as i32) >= 0 {
        *rc = v + 1;
    } else if v >= SHARED_FLAG {
        rc_retain_atomic(rc);
    }
}

#[cfg(not(feature = "shared-rc"))]
#[inline(always)]
pub unsafe fn rc_retain_raw(rc: *mut u32) {
    let v = *rc;
    if v < IMMORTAL_RC {
        *rc = v + 1;
    }
}

#[cfg(feature = "shared-rc")]
#[cold]
#[inline(never)]
unsafe fn rc_retain_atomic(rc: *mut u32) {
    use std::sync::atomic::Ordering::Relaxed;
    let a = std::sync::atomic::AtomicU32::from_ptr(rc);
    let mut v = a.load(Relaxed);
    // A word that stopped being shared (`frozen()` made it immortal) is left alone.
    while v >= SHARED_FLAG {
        match a.compare_exchange_weak(v, v + 1, Relaxed, Relaxed) {
            Ok(_) => return,
            Err(now) => v = now,
        }
    }
}

/// Release through the refcount word at `rc`; true when this was the last reference and the caller
/// must free. Zero and immortal words are inert.
#[cfg(feature = "shared-rc")]
#[inline(always)]
pub unsafe fn rc_release_raw(rc: *mut u32) -> bool {
    let v = rc_peek(rc);
    if (v as i32) > 0 {
        *rc = v - 1;
        v == 1
    } else if v >= SHARED_FLAG {
        rc_release_atomic(rc)
    } else {
        false
    }
}

#[cfg(not(feature = "shared-rc"))]
#[inline(always)]
pub unsafe fn rc_release_raw(rc: *mut u32) -> bool {
    let v = *rc;
    if v >= IMMORTAL_RC {
        false
    } else {
        *rc = v.wrapping_sub(1);
        v == 1
    }
}

/// [`rc_release_raw`] for a count that may already be zero (a sealed record or sum node released
/// after its last reference went): a zero count is left alone.
#[cfg(feature = "shared-rc")]
#[inline(always)]
pub unsafe fn rc_release_raw_zero_safe(rc: *mut u32) -> bool {
    rc_release_raw(rc)
}

#[cfg(not(feature = "shared-rc"))]
#[inline(always)]
pub unsafe fn rc_release_raw_zero_safe(rc: *mut u32) -> bool {
    let v = *rc;
    if v == 0 || v >= IMMORTAL_RC {
        false
    } else {
        *rc -= 1;
        *rc == 0
    }
}

#[cfg(feature = "shared-rc")]
#[cold]
#[inline(never)]
unsafe fn rc_release_atomic(rc: *mut u32) -> bool {
    use std::sync::atomic::Ordering::{AcqRel, Acquire};
    let a = std::sync::atomic::AtomicU32::from_ptr(rc);
    let mut v = a.load(Acquire);
    // A word at exactly `SHARED_FLAG` has count zero: decrementing it would land in the immortal range.
    while v > SHARED_FLAG {
        match a.compare_exchange_weak(v, v - 1, AcqRel, Acquire) {
            Ok(_) => return v == SHARED_FLAG + 1,
            Err(now) => v = now,
        }
    }
    false
}

/// Run `$last` when the zero-safe release of the count at `$rc` was the last reference. The plain
/// flavour spells out the plain decrement, with no shared-count test; the shared flavour goes through
/// `rc_release_raw_zero_safe`.
#[cfg(feature = "shared-rc")]
macro_rules! rc_release_zero_safe_then {
    ($rc:expr, $last:block) => {
        if crate::string::rc_release_raw_zero_safe($rc) $last
    };
}

#[cfg(not(feature = "shared-rc"))]
macro_rules! rc_release_zero_safe_then {
    ($rc:expr, $last:block) => {{
        let rc = $rc;
        if !(*rc == 0 || *rc >= crate::string::IMMORTAL_RC) {
            *rc -= 1;
            if *rc == 0 $last
        }
    }};
}
pub(crate) use rc_release_zero_safe_then;

/// The refcount of a frozen value, which is never written. In the plain runtime every count at or above
/// `IMMORTAL_RC` is frozen.
#[cfg(feature = "shared-rc")]
#[inline(always)]
pub fn rc_is_frozen(rc: u32) -> bool {
    rc == IMMORTAL_RC
}

#[cfg(not(feature = "shared-rc"))]
#[inline(always)]
pub fn rc_is_frozen(rc: u32) -> bool {
    rc >= IMMORTAL_RC
}

/// `!rc_is_frozen(rc)` for a count a retain may still change.
#[cfg(feature = "shared-rc")]
#[inline(always)]
pub fn rc_not_frozen(rc: u32) -> bool {
    rc != IMMORTAL_RC
}

#[cfg(not(feature = "shared-rc"))]
#[inline(always)]
pub fn rc_not_frozen(rc: u32) -> bool {
    rc < IMMORTAL_RC
}

/// A fast, non-cryptographic hasher for INTERNAL runtime caches keyed by unique pointers / small
/// ints (descriptor memos, the CSV intern table). The standard library's default hasher is
/// SipHash — cryptographic-grade, there to defend a `HashMap` against adversarial key collisions —
/// which is irrelevant for these internal, pointer-keyed caches that never see user-controlled keys.
/// Profiling RAPTOR (callgrind) showed SipHash lookups in the (since removed) literal-intern cache
/// were ~13% of total program cost. This FxHash-style multiply-mix is ~5–10× cheaper and
/// collision-free enough for unique-pointer keys. Use via `HashMap::<K, V, FastBuildHasher>::default()`.
#[derive(Default)]
pub(crate) struct FastHasher(u64);
impl std::hash::Hasher for FastHasher {
    #[inline]
    fn finish(&self) -> u64 {
        self.0
    }
    #[inline]
    fn write(&mut self, bytes: &[u8]) {
        let mut h = self.0;
        for &b in bytes {
            h = (h ^ b as u64).wrapping_mul(0x0100_0000_01b3);
        }
        self.0 = h;
    }
    #[inline]
    fn write_usize(&mut self, i: usize) {
        self.0 = (self.0 ^ i as u64).wrapping_mul(0x9E37_79B9_7F4A_7C15);
    }
    #[inline]
    fn write_u32(&mut self, i: u32) {
        self.0 = (self.0 ^ i as u64).wrapping_mul(0x9E37_79B9_7F4A_7C15);
    }
    #[inline]
    fn write_u64(&mut self, i: u64) {
        self.0 = (self.0 ^ i).wrapping_mul(0x9E37_79B9_7F4A_7C15);
    }
}
pub(crate) type FastBuildHasher = std::hash::BuildHasherDefault<FastHasher>;

thread_local! {
    /// Intern table for CSV field strings (scope: feed-load only — CSV record values).
    ///
    /// Equal byte sequences share ONE immortal `LinString`. On a cache hit the stored pointer is
    /// returned directly (no alloc, no copy, pointer-identity key compare in `lin_string_eq`).
    /// On a miss the bytes are allocated IMMORTAL (refcount = IMMORTAL_RC) and stored. Immortal
    /// strings are never freed — sound for feed data (load-once, lives the whole run).
    ///
    /// Thread-local (no locking): each thread builds its own table. Immortal pointers from one
    /// thread are safe to pass to another (retain/release no-op on them).
    static CSV_INTERN_TABLE: RefCell<CsvInternTable> = RefCell::new(CsvInternTable::default());

    /// Counters for the intern table: (hits, misses). Reported on request via
    /// `lin_csv_intern_stats`. `thread_local!` so no atomic overhead on the hot path.
    static CSV_INTERN_HITS: RefCell<u64> = RefCell::new(0);
    static CSV_INTERN_MISSES: RefCell<u64> = RefCell::new(0);
}

/// The CSV intern table. A field of up to eight bytes is keyed by its bytes packed into a word and
/// its length, which spares hashing it byte by byte and comparing it through `memcmp`; a longer one
/// by its exact bytes.
#[derive(Default)]
pub(crate) struct CsvInternTable {
    short: HashMap<ShortField, *mut LinString, std::hash::BuildHasherDefault<ShortFieldHasher>>,
    long: HashMap<Box<[u8]>, *mut LinString, FastBuildHasher>,
    /// Lookups of a field the table did not hold.
    pub(crate) misses: u32,
}

/// The most strings one thread's table holds, so that reading file after file cannot grow it for
/// ever.
const TABLE_LIMIT: usize = 1 << 20;

/// The longest field [`short_word`] holds whole.
const SHORT_FIELD: usize = 8;

impl CsvInternTable {
    fn len(&self) -> usize {
        self.short.len() + self.long.len()
    }

    fn is_full(&self) -> bool {
        self.len() >= TABLE_LIMIT
    }
}

/// The length keeps a field apart from a longer one that ends in NUL bytes.
#[derive(Clone, Copy, PartialEq, Eq)]
struct ShortField {
    word: u64,
    len: u32,
}

impl std::hash::Hash for ShortField {
    #[inline]
    fn hash<H: std::hash::Hasher>(&self, state: &mut H) {
        state.write_u64(self.word ^ (self.len as u64).wrapping_mul(0x9E37_79B9_7F4A_7C15));
    }
}

/// Folds the whole 128-bit product, so that fields differing only in their last bytes still differ
/// in the low bits that pick a bucket.
#[derive(Default)]
struct ShortFieldHasher(u64);

impl std::hash::Hasher for ShortFieldHasher {
    #[inline]
    fn finish(&self) -> u64 {
        self.0
    }
    fn write(&mut self, _: &[u8]) {
        unreachable!("a short field hashes as one word")
    }
    #[inline]
    fn write_u64(&mut self, i: u64) {
        let product = u128::from(i) * 0x2545_F491_4F6C_DD1D;
        self.0 = product as u64 ^ (product >> 64) as u64;
    }
}

/// The bytes of a field of at most [`SHORT_FIELD`] bytes, little end first and zero above them,
/// read without touching anything outside the field.
#[inline]
fn short_word(field: &[u8]) -> u64 {
    let n = field.len();
    debug_assert!(n <= SHORT_FIELD);
    if let (Some(head), Some(tail)) = (field.first_chunk::<4>(), field.last_chunk::<4>()) {
        // The two reads overlap when n < 8, on equal bytes.
        u64::from(u32::from_le_bytes(*head)) | u64::from(u32::from_le_bytes(*tail)) << (8 * (n - 4))
    } else if n > 0 {
        u64::from(field[0])
            | u64::from(field[n / 2]) << (8 * (n / 2))
            | u64::from(field[n - 1]) << (8 * (n - 1))
    } else {
        0
    }
}

/// Whether the string `s` holds exactly `field`.
///
/// SAFETY: `s` must be a live `LinString`.
#[inline]
pub(crate) unsafe fn holds_csv_field(s: *const LinString, field: &[u8]) -> bool {
    if (*s).len as usize != field.len() {
        return false;
    }
    let held = std::slice::from_raw_parts((*s).data.as_ptr(), field.len());
    if field.len() <= SHORT_FIELD {
        short_word(held) == short_word(field)
    } else {
        held == field
    }
}

/// Borrow the CSV intern table once and run `f` against it. Safe to hold across a whole row's
/// fields because nothing in the row-build path (`lin_map_set`, `lin_string_release`,
/// `lin_string_alloc`) re-enters `CSV_INTERN_TABLE`, so there is no `RefCell` reentrancy.
#[inline]
pub(crate) fn with_csv_intern_table<R>(f: impl FnOnce(&mut CsvInternTable) -> R) -> R {
    CSV_INTERN_TABLE.with(|tbl| f(&mut tbl.borrow_mut()))
}

/// A ref to the immortal string `table` holds for `bytes`, so that equal fields are
/// pointer-identical. A field not there before is counted in [`CsvInternTable::misses`], and a full
/// table gives it a new counted string.
#[inline]
pub(crate) unsafe fn intern_csv_field_in(table: &mut CsvInternTable, bytes: &[u8]) -> *mut LinString {
    if bytes.len() <= SHORT_FIELD {
        let key = ShortField { word: short_word(bytes), len: bytes.len() as u32 };
        if let Some(&ptr) = table.short.get(&key) {
            return ptr;
        }
        table.misses = table.misses.wrapping_add(1);
        if table.is_full() {
            return lin_string_from_bytes(bytes.as_ptr(), key.len as usize);
        }
        let ptr = immortal_csv_field(bytes);
        table.short.insert(key, ptr);
        ptr
    } else {
        if let Some(&ptr) = table.long.get(bytes) {
            return ptr;
        }
        table.misses = table.misses.wrapping_add(1);
        if table.is_full() {
            return lin_string_from_bytes(bytes.as_ptr(), bytes.len());
        }
        let ptr = immortal_csv_field(bytes);
        table.long.insert(bytes.to_vec().into_boxed_slice(), ptr);
        ptr
    }
}

unsafe fn immortal_csv_field(bytes: &[u8]) -> *mut LinString {
    let ptr = lin_string_alloc(bytes.len());
    (*ptr).refcount = IMMORTAL_RC;
    std::ptr::copy_nonoverlapping(bytes.as_ptr(), (*ptr).data.as_mut_ptr(), bytes.len());
    LinString::store_hash(ptr, string_hash_word(bytes));
    #[cfg(feature = "lsan-roots")]
    CSV_INTERNED_ROOTS.lock().unwrap_or_else(|e| e.into_inner()).push(ptr as usize);
    ptr
}

/// The interned strings are only reachable through the per-thread table, which is dropped when its
/// thread exits (the values have no `Drop`). The `lsan-roots` build (the ASan runtime) also records
/// each one in a static so LeakSanitizer sees the deliberately immortal strings as reachable.
#[cfg(feature = "lsan-roots")]
static CSV_INTERNED_ROOTS: std::sync::Mutex<Vec<usize>> = std::sync::Mutex::new(Vec::new());

/// Read out the CSV intern stats (hits, misses, distinct count) for a given thread and print them
/// to stderr. Used by the bench/gate to validate the intern mechanism is firing.
#[no_mangle]
pub extern "C" fn lin_csv_intern_report() {
    let (hits, misses, distinct) = CSV_INTERN_TABLE.with(|tbl| {
        let h = CSV_INTERN_HITS.with(|h| *h.borrow());
        let m = CSV_INTERN_MISSES.with(|m| *m.borrow());
        let table = tbl.borrow();
        let d = table.len();
        (h, m, d)
    });
    eprintln!("[csv-intern] hits={hits} misses={misses} distinct_strings={distinct}");
}

/// Increment a string's refcount, leaving immortal (interned) strings untouched.
/// All retain paths that touch a `LinString` go through this so an immortal string can never
/// overflow its refcount. Null-safe. Inlined to keep the ordinary path a single branch + add.
#[inline]
pub unsafe fn lin_string_inc_ref(s: *mut LinString) {
    if s.is_null() {
        return;
    }
    rc_inc!(s as *mut u32);
}

/// A constant-size immortal `LinString` living on the stack, for runtime-internal field lookups by a
/// fixed Rust-literal name (`"type"`, `"message"`). Its refcount is `IMMORTAL_RC` and its hash is
/// precomputed, so retain/release/hash never write to it. The pointer is only valid while the
/// `StackStr` is alive: do not store it in anything that outlives the lookup.
#[repr(C)]
pub(crate) struct StackStr<const N: usize> {
    refcount: u32,
    len: u32,
    hash: u64,
    data: [u8; N],
}

impl<const N: usize> StackStr<N> {
    pub(crate) fn new(bytes: &[u8; N]) -> Self {
        StackStr {
            refcount: IMMORTAL_RC,
            len: N as u32,
            hash: lin_common::hash::hash_word(bytes),
            data: *bytes,
        }
    }

    pub(crate) fn as_ptr(&self) -> *mut LinString {
        self as *const Self as *mut LinString
    }
}

impl LinString {
    pub unsafe fn as_str(&self) -> &str {
        let slice = std::slice::from_raw_parts(self.data.as_ptr(), self.len as usize);
        std::str::from_utf8_unchecked(slice)
    }

    /// The cached hash word viewed as an atomic cell.
    ///
    /// Every runtime access to `LinString.hash` goes through this view (relaxed): read-only string
    /// operations on a string shared between threads may all try to fill the word, and the value
    /// is a pure function of the bytes, so any interleaving stores the same word and a reader that
    /// sees a stale 0 just recomputes it. Compiled code reads the word with plain loads for the
    /// inline map probe; on the supported targets an aligned 8-byte relaxed load is the same
    /// instruction, and a stale 0 there falls back to the runtime path.
    /// Takes a raw pointer, not `&self`: the cache write-back must not go through a shared
    /// reference, whose `readonly` guarantee lets LLVM delete the store once this is inlined.
    /// SAFETY: `this` must be non-null and point to a live `LinString`, writable unless the word
    /// is already populated (never rodata with an unpopulated word).
    #[inline(always)]
    unsafe fn hash_cell(this: *const LinString) -> *const std::sync::atomic::AtomicU64 {
        std::ptr::addr_of!((*this).hash) as *const std::sync::atomic::AtomicU64
    }

    #[inline(always)]
    pub(crate) unsafe fn load_hash(this: *const LinString) -> u64 {
        (*Self::hash_cell(this)).load(std::sync::atomic::Ordering::Relaxed)
    }

    #[inline(always)]
    pub(crate) unsafe fn store_hash(this: *const LinString, word: u64) {
        (*Self::hash_cell(this)).store(word, std::sync::atomic::Ordering::Relaxed)
    }

    /// Return the cached hash word of this string's bytes (`lin_common::hash::hash_word`: multiply-fold
    /// with the ASCII state in bits 48-49), computing it if absent.
    /// A zero `hash` field means "not yet computed"; this writes the computed value back.
    /// SAFETY: as `hash_cell`; must not be called on a string stored in read-only memory (rodata)
    /// whose word is unpopulated. Callers that deal with potentially-rodata strings
    /// (codegen-emitted literals) must ensure the hash was precomputed at construction time (as
    /// `lin_string_literal` and `compile_string_lit` do).
    #[inline]
    pub unsafe fn get_or_init_hash(this: *const LinString) -> u64 {
        let cached = Self::load_hash(this);
        if cached != 0 {
            return cached;
        }
        let bytes = std::slice::from_raw_parts((*this).data.as_ptr(), (*this).len as usize);
        let h = string_hash_word(bytes);
        Self::store_hash(this, h);
        h
    }
}

impl LinString {
    /// Whether the string is all ASCII, from the state folded into the cached hash word.
    /// With `compute` false an uncomputed word yields `None`; with `compute` true the word is
    /// computed and cached first (one pass), so the answer is always `Some`.
    ///
    /// See `hash_cell` for the access discipline.
    #[inline]
    pub unsafe fn is_ascii_cached(this: *const LinString, compute: bool) -> Option<bool> {
        let mut word = Self::load_hash(this);
        if word == 0 {
            if !compute {
                return None;
            }
            let bytes = std::slice::from_raw_parts((*this).data.as_ptr(), (*this).len as usize);
            word = string_hash_word(bytes);
            Self::store_hash(this, word);
        }
        Some(lin_common::hash::ascii_state(word) == lin_common::hash::ASCII_STATE_ASCII)
    }

    /// ASCII state for an operation that would otherwise scan `scan_len` bytes of this string.
    /// A cached word answers immediately. Otherwise the cheap prefix scan is left to the caller
    /// (`None`) until repeated operations on this same string have scanned a few string-lengths
    /// of bytes in total, at which point the word is computed once (ski-rental), so a loop over
    /// a long string becomes O(1) per call while a one-shot operation never hashes the string.
    #[inline]
    pub unsafe fn ascii_known(this: *const LinString, scan_len: usize) -> Option<bool> {
        if let Some(v) = Self::is_ascii_cached(this, false) {
            return Some(v);
        }
        if scan_len < ASCII_PROBE_THRESHOLD {
            return None;
        }
        let len = (*this).len as usize;
        // Hashing a short string once costs less than keeping count of the scans of it.
        if len <= SHORT_HASHED_LEN {
            return Self::is_ascii_cached(this, true);
        }
        let addr = this as usize;
        let pay = SCAN_DEBT.with(|d| {
            let mut slots = d.get();
            let pos = slots.iter().position(|&(a, _)| a == addr).unwrap_or(SCAN_DEBT_SLOTS - 1);
            let debt = if slots[pos].0 == addr { slots[pos].1.saturating_add(scan_len) } else { scan_len };
            slots.copy_within(0..pos, 1);
            slots[0] = (addr, debt);
            d.set(slots);
            debt >= len.saturating_mul(4)
        });
        if pay { Self::is_ascii_cached(this, true) } else { None }
    }
}

thread_local! {
    /// (string address, bytes scanned so far) for the few strings most recently probed by
    /// `ascii_known`, most recent first, so a loop over several strings still accumulates.
    /// Only a heuristic: a stale match merely hashes a string slightly early.
    static SCAN_DEBT: std::cell::Cell<[(usize, usize); SCAN_DEBT_SLOTS]> =
        const { std::cell::Cell::new([(0, 0); SCAN_DEBT_SLOTS]) };
}

const SCAN_DEBT_SLOTS: usize = 4;

/// Below this many scanned bytes the prefix scan is cheaper than any bookkeeping.
const ASCII_PROBE_THRESHOLD: usize = 32;

/// The longest string [`LinString::ascii_known`] hashes on its first long enough scan.
const SHORT_HASHED_LEN: usize = 256;

/// Longer non-ASCII strings keep a [`Cursor`]; shorter ones are counted from the start, a word at a time.
const CURSOR_MIN_LEN: usize = 64;
const CURSOR_SLOTS: usize = 4;
const COUNT_UNKNOWN: u32 = u32::MAX;

/// A remembered position in a non-ASCII string, so that indexing it in a loop costs the distance moved
/// rather than a walk from the start. The string header has no room for one, and a shared or frozen
/// string must not be written, so cursors are per thread.
///
/// A cursor is matched on address, length and hash word. `lin_string_free` drops the freeing thread's
/// cursor, but one left by a string another thread freed also matches a different string at that address
/// with the same length and a colliding hash. Its `cp` and `count` then give wrong characters; `seek`
/// checks `byte`, so it still only ever reads whole ones.
#[derive(Clone, Copy)]
struct Cursor {
    addr: usize,
    word: u64,
    len: u32,
    /// Codepoints in the string, or `COUNT_UNKNOWN`.
    count: u32,
    /// Codepoint index `cp` starts at byte `byte`.
    cp: u32,
    byte: u32,
}

const NO_CURSOR: Cursor = Cursor { addr: 0, word: 0, len: 0, count: COUNT_UNKNOWN, cp: 0, byte: 0 };

thread_local! {
    /// Most recently used first.
    static CURSORS: std::cell::Cell<[Cursor; CURSOR_SLOTS]> = const { std::cell::Cell::new([NO_CURSOR; CURSOR_SLOTS]) };
}

/// Whether `s` is indexed through a cursor. `scan_len` is what the caller would otherwise scan.
#[inline]
unsafe fn uses_cursor(s: *const LinString, scan_len: usize) -> bool {
    (*s).len as usize > CURSOR_MIN_LEN && LinString::ascii_known(s, scan_len) == Some(false)
}

/// Run `f` on the cursor of `s`, which `uses_cursor` has accepted.
unsafe fn with_cursor<R>(s: *const LinString, f: impl FnOnce(&[u8], &mut Cursor) -> R) -> R {
    let bytes = std::slice::from_raw_parts((*s).data.as_ptr(), (*s).len as usize);
    let (addr, word, len) = (s as usize, LinString::load_hash(s), (*s).len);
    CURSORS.with(|cell| {
        // SAFETY: only this thread reaches the slots, and `f` does not index or free a string.
        let slots = &mut *cell.as_ptr();
        let matches = |c: &Cursor| c.addr == addr && c.word == word && c.len == len;
        if !matches(&slots[0]) {
            let found = slots.iter().position(matches);
            slots[..=found.unwrap_or(CURSOR_SLOTS - 1)].rotate_right(1);
            if found.is_none() {
                slots[0] = Cursor { addr, word, len, ..NO_CURSOR };
            }
        }
        f(bytes, &mut slots[0])
    })
}

fn forget_cursor(addr: usize) {
    // A string may be freed while the thread is being torn down.
    let _ = CURSORS.try_with(|cell| {
        let mut slots = cell.get();
        if let Some(c) = slots.iter_mut().find(|c| c.addr == addr) {
            *c = NO_CURSOR;
            cell.set(slots);
        }
    });
}

impl Cursor {
    fn count(&mut self, bytes: &[u8]) -> u32 {
        if self.count == COUNT_UNKNOWN {
            self.count = count_codepoints(bytes) as u32;
        }
        self.count
    }

    /// The byte offset of codepoint `target`, or the string's length when `target` is past the end.
    /// Walks from the nearest of the start, the end and the last position.
    fn seek(&mut self, bytes: &[u8], target: u32) -> usize {
        let boundary = |b: u8| b & 0xC0 != 0x80;
        let at = self.byte as usize;
        if at > bytes.len() || (at < bytes.len() && !boundary(bytes[at])) {
            (self.cp, self.byte) = (0, 0);
        }
        if target < self.cp.abs_diff(target) {
            (self.cp, self.byte) = (0, 0);
        }
        if self.count != COUNT_UNKNOWN && self.count.abs_diff(target) < self.cp.abs_diff(target) {
            (self.cp, self.byte) = (self.count, self.len);
        }
        let (mut cp, mut byte) = (self.cp, self.byte as usize);
        if cp < target {
            let ahead = (target - cp) as usize;
            let rest = &bytes[byte..];
            let at = byte_of_char(rest, ahead);
            cp = if at < rest.len() { target } else { cp + count_codepoints(rest) as u32 };
            byte += at;
        }
        while cp > target && byte > 0 {
            byte -= 1;
            while byte > 0 && !boundary(bytes[byte]) {
                byte -= 1;
            }
            cp -= 1;
        }
        (self.cp, self.byte) = (cp, byte as u32);
        byte
    }

    /// The codepoint index of the character at byte offset `at`, counted from the cursor's position,
    /// which must be a `seek`'s and moves to `at`.
    fn index_of_byte(&mut self, bytes: &[u8], at: usize) -> u32 {
        let from = self.byte as usize;
        let cp = if at >= from {
            self.cp.saturating_add(count_codepoints(&bytes[from..at]) as u32)
        } else {
            self.cp.saturating_sub(count_codepoints(&bytes[at..from]) as u32)
        };
        (self.cp, self.byte) = (cp, at as u32);
        cp
    }
}

/// The codepoint at `index` when it is the one the most recent cursor stands on, or the next one: the
/// steps of an indexing loop. `None` leaves the answer to the general path.
#[inline(always)]
unsafe fn cursor_step(s: *const LinString, index: i32) -> Option<char> {
    let len = (*s).len;
    if len as usize <= CURSOR_MIN_LEN || index < 0 {
        return None;
    }
    // Only the slot's address is taken inside `with`, which keeps the access small enough to inline.
    // SAFETY: only this thread reaches the slots, and nothing here indexes or frees a string.
    let c = &mut (*CURSORS.with(std::cell::Cell::as_ptr))[0];
    let index = index as u32;
    if c.addr != s as usize || c.len != len || index.wrapping_sub(c.cp) > 1 || c.word != LinString::load_hash(s) {
        return None;
    }
    let bytes = std::slice::from_raw_parts((*s).data.as_ptr(), len as usize);
    // A stale cursor's offset need not be on a character boundary.
    let starts_char = |at: usize| bytes.get(at).is_some_and(|b| b & 0xC0 != 0x80);
    let mut at = c.byte as usize;
    if !starts_char(at) {
        return None;
    }
    if index != c.cp {
        at += char_width(bytes[at]);
        if !starts_char(at) {
            return None;
        }
        (c.cp, c.byte) = (index, at as u32);
    }
    decode_at(bytes, at, char_width(bytes[at]))
}

/// The bytes of the character that starts with `lead`.
#[inline(always)]
fn char_width(lead: u8) -> usize {
    match lead {
        0x00..=0x7F => 1,
        0x80..=0xDF => 2,
        0xE0..=0xEF => 3,
        _ => 4,
    }
}

/// The codepoint of the `width` bytes of UTF-8 at `at`, `None` if the string ends inside it.
#[inline(always)]
fn decode_at(bytes: &[u8], at: usize, width: usize) -> Option<char> {
    let tail = |b: u8| (b & 0x3F) as u32;
    let code = match *bytes.get(at..at + width)? {
        [a] => a as u32,
        [a, b] => ((a & 0x1F) as u32) << 6 | tail(b),
        [a, b, c] => ((a & 0x0F) as u32) << 12 | tail(b) << 6 | tail(c),
        [a, b, c, d] => ((a & 0x07) as u32) << 18 | tail(b) << 12 | tail(c) << 6 | tail(d),
        _ => return None,
    };
    char::from_u32(code)
}

/// The codepoint at `index` (negative counts from the end) of a string indexed through a cursor, `None`
/// inside when out of range. `None` outside when `s` has no cursor.
#[inline]
unsafe fn cursor_char(s: *const LinString, index: i32) -> Option<Option<char>> {
    if (*s).len as usize <= CURSOR_MIN_LEN {
        return None;
    }
    long_cursor_char(s, index)
}

#[inline(never)]
unsafe fn long_cursor_char(s: *const LinString, index: i32) -> Option<Option<char>> {
    let scan_len = if index < 0 { (*s).len as usize } else { (index as usize + 1).min((*s).len as usize) };
    if !uses_cursor(s, scan_len) {
        return None;
    }
    Some(with_cursor(s, |bytes, cursor| {
        let index = if index < 0 { index as i64 + cursor.count(bytes) as i64 } else { index as i64 };
        let at = cursor.seek(bytes, u32::try_from(index).ok()?);
        std::str::from_utf8_unchecked(&bytes[at..]).chars().next()
    }))
}

/// Cached hash word for a string's bytes; see `lin_common::hash::hash_word`.
#[inline]
pub(crate) fn string_hash_word(bytes: &[u8]) -> u64 {
    lin_common::hash::hash_word(bytes)
}

// ---------------------------------------------------------------------------
// String allocation
//
// The global allocator is mimalloc, whose per-thread small-block fast path is cheaper than the
// global `Mutex`-guarded freelist this module used to keep (a lock + unlock per alloc/free, and
// cross-thread contention under async workloads). Strings go straight to the allocator.
// ---------------------------------------------------------------------------

/// LinString header size in bytes (refcount:u32 + len:u32 + hash:u64 = 16 bytes).
pub(crate) const HEADER_SIZE: usize = std::mem::size_of::<LinString>();
/// Alignment requirement for LinString allocations (u64 in header = 8 bytes).
const HEADER_ALIGN: usize = std::mem::align_of::<u64>();

/// The message of every `String` which would be longer than its header's `u32` can say.
pub(crate) const TOO_LONG: &str = "Runtime error: string overflow: combined length exceeds 4 GB";

/// `len` bytes as a `String`'s length, `None` past the limit.
#[inline]
pub(crate) fn string_len(len: usize) -> Option<u32> {
    u32::try_from(len).ok()
}

/// [`string_len`], faulting past the limit: for a string a program can ask to be that long, so that
/// one inside an async boundary becomes an `Error`.
#[inline]
pub(crate) fn checked_len(len: usize) -> u32 {
    string_len(len).unwrap_or_else(|| crate::fault::runtime_fault(TOO_LONG))
}

/// A new string holding `bytes`, faulting past the limit.
#[inline]
pub(crate) unsafe fn string_of(bytes: &[u8]) -> *mut LinString {
    checked_len(bytes.len());
    lin_string_from_bytes(bytes.as_ptr(), bytes.len())
}

/// The allocators' own guard, so that no length is ever cut short. It ends the process rather than
/// unwinds: most of what allocates cannot unwind.
#[inline]
fn alloc_len(len: usize) -> u32 {
    string_len(len).unwrap_or_else(|| too_long_to_allocate())
}

#[cold]
#[inline(never)]
fn too_long_to_allocate() -> ! {
    eprintln!("{TOO_LONG}");
    std::process::exit(1)
}

#[no_mangle]
pub unsafe extern "C" fn lin_string_alloc(len: usize) -> *mut LinString {
    let len = alloc_len(len);
    let layout = Layout::from_size_align_unchecked(HEADER_SIZE + len as usize, HEADER_ALIGN);
    let ptr = crate::alloc_object_zeroed(layout) as *mut LinString;
    (*ptr).refcount = 1;
    (*ptr).len = len;
    ptr
}

/// Allocate a string whose payload the caller overwrites completely before it is observed.
#[inline]
pub(crate) unsafe fn string_alloc_uninit(len: usize) -> *mut LinString {
    let len = alloc_len(len);
    let layout = Layout::from_size_align_unchecked(HEADER_SIZE + len as usize, HEADER_ALIGN);
    let ptr = crate::alloc_object(layout) as *mut LinString;
    if ptr.is_null() {
        std::alloc::handle_alloc_error(layout);
    }
    (*ptr).refcount = 1;
    (*ptr).len = len;
    LinString::store_hash(ptr, 0);
    ptr
}

#[no_mangle]
pub unsafe extern "C" fn lin_string_free(s: *mut LinString) {
    if (*s).len as usize > CURSOR_MIN_LEN
        && lin_common::hash::ascii_state(LinString::load_hash(s)) == lin_common::hash::ASCII_STATE_NON_ASCII
    {
        forget_cursor(s as usize);
    }
    let layout = Layout::from_size_align_unchecked(HEADER_SIZE + (*s).len as usize, HEADER_ALIGN);
    dealloc(s as *mut u8, layout);
}

/// Decrement refcount and free if zero.
#[no_mangle]
pub unsafe extern "C" fn lin_string_release(s: *mut LinString) {
    release_string(s)
}

/// [`lin_string_release`], inline for a loop over many strings.
#[inline(always)]
pub(crate) unsafe fn release_string(s: *mut LinString) {
    if s.is_null() {
        return;
    }
    // Immortal (interned) string literals carry a saturated refcount and must never be freed or
    // decremented — they are shared, allocated once, and outlive every container that borrows
    // them. Return before the underflow assert and the decrement. Single predictable branch on
    // the hot release path (the sentinel comparison); ordinary strings fall through unchanged.
    debug_assert!(rc_peek(s as *const u32) > 0, "lin_string_release: refcount underflow (double free)");
    rc_dec_then!(s as *mut u32, {
        lin_string_free(s);
    });
}

/// Create a LinString from a raw byte pointer + length. Copies the bytes.
#[no_mangle]
pub unsafe extern "C" fn lin_string_from_bytes(data: *const u8, len: usize) -> *mut LinString {
    let ptr = string_alloc_uninit(len);
    if len > 0 {
        std::ptr::copy_nonoverlapping(data, (*ptr).data.as_mut_ptr(), len);
    }
    ptr
}

#[no_mangle]
pub unsafe extern "C-unwind" fn lin_string_concat(a: *const LinString, b: *const LinString) -> *mut LinString {
    let a_len = (*a).len;
    let b_len = (*b).len;
    let new_len = a_len.checked_add(b_len).unwrap_or_else(|| {
        crate::fault::runtime_fault("Runtime error: string concatenation overflow: combined length exceeds 4 GB")
    });
    let ptr = lin_string_alloc(new_len as usize);
    let dst = (*ptr).data.as_mut_ptr();
    std::ptr::copy_nonoverlapping((*a).data.as_ptr(), dst, a_len as usize);
    std::ptr::copy_nonoverlapping((*b).data.as_ptr(), dst.add(a_len as usize), b_len as usize);
    ptr
}

/// Concatenate `n` strings in a single allocation.
/// `parts` is a pointer to an array of `n` `*const LinString` pointers.
#[no_mangle]
pub unsafe extern "C-unwind" fn lin_string_build_n(parts: *const *const LinString, n: u32) -> *mut LinString {
    let parts = std::slice::from_raw_parts(parts, n as usize);
    let total_len: u32 = parts.iter().try_fold(0u32, |acc, &s| acc.checked_add((*s).len)).unwrap_or_else(|| {
        crate::fault::runtime_fault("Runtime error: string build_n overflow: combined length exceeds 4 GB")
    });
    let ptr = string_alloc_uninit(total_len as usize);
    let mut dst = (*ptr).data.as_mut_ptr();
    for &s in parts {
        let len = (*s).len as usize;
        std::ptr::copy_nonoverlapping((*s).data.as_ptr(), dst, len);
        dst = dst.add(len);
    }
    ptr
}

use lin_common::tags::{PART_BOOL, PART_F32, PART_F64, PART_I64, PART_STR, PART_U64};

/// Bytes of formatted scalar parts that `lin_string_build_parts` keeps on the stack.
const PARTS_SCRATCH: usize = 512;
const PARTS_INLINE: usize = 16;

struct PartsScratch {
    base: *mut u8,
    used: usize,
    spill: Vec<Vec<u8>>,
}

impl PartsScratch {
    /// Keep `bytes` alive until the build finishes and return where they live.
    #[inline(always)]
    unsafe fn put(&mut self, bytes: &[u8]) -> (*const u8, usize) {
        if self.used + bytes.len() <= PARTS_SCRATCH {
            let p = self.base.add(self.used);
            std::ptr::copy_nonoverlapping(bytes.as_ptr(), p, bytes.len());
            self.used += bytes.len();
            (p as *const u8, bytes.len())
        } else {
            self.spill.push(bytes.to_vec());
            (self.spill.last().unwrap().as_ptr(), bytes.len())
        }
    }
}

/// Where each part's bytes are (a null pointer for an integer, formatted when written) and how many.
type PartSlot = (*const u8, usize);

/// Measure the parts of one interpolation and hand `f` their slots and total byte length.
#[inline(always)]
unsafe fn with_parts<R>(
    kinds: *const u8,
    vals: *const u64,
    n: usize,
    f: impl FnOnce(*const PartSlot, usize) -> R,
) -> R {
    use std::mem::MaybeUninit;
    let mut scratch_buf = MaybeUninit::<[u8; PARTS_SCRATCH]>::uninit();
    let mut scratch = PartsScratch { base: scratch_buf.as_mut_ptr() as *mut u8, used: 0, spill: Vec::new() };
    let mut inline_slots = MaybeUninit::<[MaybeUninit<PartSlot>; PARTS_INLINE]>::uninit();
    let mut heap_slots: Vec<MaybeUninit<PartSlot>>;
    let slots: *mut MaybeUninit<PartSlot> = if n <= PARTS_INLINE {
        inline_slots.as_mut_ptr() as *mut MaybeUninit<PartSlot>
    } else {
        heap_slots = vec![MaybeUninit::uninit(); n];
        heap_slots.as_mut_ptr()
    };
    let mut total = 0usize;
    for i in 0..n {
        let v = *vals.add(i);
        let kind = *kinds.add(i);
        let slot = match kind {
            PART_STR => {
                let s = v as *const LinString;
                ((*s).data.as_ptr(), (*s).len as usize)
            }
            PART_I64 => (std::ptr::null(), dec_len_i64(v as i64)),
            PART_U64 => (std::ptr::null(), dec_len_u64(v)),
            PART_F64 | PART_F32 => {
                let f = if kind == PART_F64 { f64::from_bits(v) } else { f32_display_f64(f32::from_bits(v as u32)) };
                let mut buf = StackBuf::new();
                fmt_f64_into(&mut buf, f);
                scratch.put(buf.as_bytes())
            }
            PART_BOOL => {
                let t: &'static str = if v & 1 != 0 { "true" } else { "false" };
                (t.as_ptr(), t.len())
            }
            _ => ("null".as_ptr(), 4),
        };
        (*slots.add(i)).write(slot);
        total += slot.1;
    }
    f(slots as *const PartSlot, total)
}

/// Write parts `from..n` at `dst`.
#[inline(always)]
unsafe fn write_parts(mut dst: *mut u8, kinds: *const u8, vals: *const u64, slots: *const PartSlot, from: usize, n: usize) {
    for i in from..n {
        let (p, len) = *slots.add(i);
        if p.is_null() {
            let v = *vals.add(i);
            if *kinds.add(i) == PART_I64 {
                write_i64_at(dst, len, v as i64);
            } else {
                write_u64_at(dst, len, v);
            }
        } else {
            std::ptr::copy_nonoverlapping(p, dst, len);
        }
        dst = dst.add(len);
    }
}

/// The length of `n`'s decimal form, for generated code that appends it.
#[no_mangle]
pub extern "C" fn lin_dec_len_u64(n: u64) -> u64 {
    dec_len_u64(n) as u64
}

#[no_mangle]
pub extern "C" fn lin_dec_len_i64(n: i64) -> u64 {
    dec_len_i64(n) as u64
}

/// Write the `len`-byte decimal form of `n` at `dst`, `len` being its `lin_dec_len_*`.
#[no_mangle]
pub unsafe extern "C" fn lin_dec_write_u64(dst: *mut u8, len: u64, n: u64) {
    write_u64_at(dst, len as usize, n)
}

#[no_mangle]
pub unsafe extern "C" fn lin_dec_write_i64(dst: *mut u8, len: u64, n: i64) {
    write_i64_at(dst, len as usize, n)
}

/// Concatenate `n` typed parts in a single allocation. `kinds[i]` is a `PART_*` tag and `vals[i]`
/// the part's raw 64 bits: a borrowed `*const LinString`, an `i64`/`u64`, `f64` bits, `f32` bits
/// in the low half, or a bool. Scalars render exactly as their `toString`.
#[no_mangle]
pub unsafe extern "C-unwind" fn lin_string_build_parts(kinds: *const u8, vals: *const u64, n: u32) -> *mut LinString {
    let n = n as usize;
    with_parts(kinds, vals, n, |slots, total| {
        let total_len = u32::try_from(total).unwrap_or_else(|_| {
            crate::fault::runtime_fault("Runtime error: string build_parts overflow: combined length exceeds 4 GB")
        });
        let ptr = string_alloc_uninit(total_len as usize);
        write_parts((*ptr).data.as_mut_ptr(), kinds, vals, slots, 0, n);
        ptr
    })
}

/// The string generated code writes an interpolation's parts into: `len` bytes, all to be written
/// before it is observed. `len` is the sum of the parts' lengths, which may not fit a string.
#[no_mangle]
pub unsafe extern "C-unwind" fn lin_string_alloc_parts(len: u64) -> *mut LinString {
    let len = u32::try_from(len).unwrap_or_else(|_| {
        crate::fault::runtime_fault("Runtime error: string build_parts overflow: combined length exceeds 4 GB")
    });
    string_alloc_uninit(len as usize)
}

/// Whether a string's allocation is at least the size class of its length, which generated code
/// relies on to append without asking: true under mimalloc, unless allocations are accounted by size.
#[no_mangle]
pub static lin_string_room_is_class: u8 = cfg!(all(feature = "mimalloc-allocator", not(feature = "leak-count"))) as u8;

/// [`lin_string_build_parts`] for an interpolation whose first part is a string the caller is about
/// to drop. When the only references to it are the `expected` ones the caller will give up (its own,
/// and that of `slot` when that variable is about to be overwritten with the result), the other parts
/// are appended to it in place: the string may move, `slot` is updated, and the result carries one
/// reference on top of the `expected` ones, and `vals[0]` holds its address. Otherwise a fresh string
/// is built and nothing changes.
/// A shared, frozen or literal string has a count no `expected` equals.
#[no_mangle]
pub unsafe extern "C-unwind" fn lin_string_append(
    kinds: *const u8,
    vals: *mut u64,
    n: u32,
    slot: *mut *mut LinString,
    expected: u32,
) -> *mut LinString {
    let first = *vals as *mut LinString;
    if expected == 0
        || rc_peek(first as *const u32) != expected
        || (!slot.is_null() && *slot != first)
        || (1..n as usize).any(|i| *kinds.add(i) == PART_STR && *vals.add(i) == first as u64)
    {
        return lin_string_build_parts(kinds, vals, n);
    }
    let n = n as usize;
    let old_len = (*first).len;
    // One string appended to another, the usual `out = "${out}x"`, needs no part measuring.
    if n == 2 && *kinds.add(1) == PART_STR {
        let piece = *vals.add(1) as *const LinString;
        let len = (*piece).len;
        if let Some(new_len) = old_len.checked_add(len) {
            let s = string_reserve(first, new_len);
            std::ptr::copy_nonoverlapping((*piece).data.as_ptr(), (*s).data.as_mut_ptr().add(old_len as usize), len as usize);
            return finish_append(s, new_len, vals, slot, expected);
        }
    }
    with_parts(kinds, vals, n, |slots, total| {
        let new_len = u32::try_from(total).unwrap_or_else(|_| {
            crate::fault::runtime_fault("Runtime error: string build_parts overflow: combined length exceeds 4 GB")
        });
        let s = string_reserve(first, new_len);
        write_parts((*s).data.as_mut_ptr().add(old_len as usize), kinds, vals, slots, 1, n);
        finish_append(s, new_len, vals, slot, expected)
    })
}

/// Publish a string appended to in place: see [`lin_string_append`] for `vals`, `slot` and `expected`.
#[inline(always)]
unsafe fn finish_append(
    s: *mut LinString,
    new_len: u32,
    vals: *mut u64,
    slot: *mut *mut LinString,
    expected: u32,
) -> *mut LinString {
    (*s).len = new_len;
    (*s).refcount = expected + 1;
    LinString::store_hash(s, 0);
    *vals = s as u64;
    if !slot.is_null() {
        *slot = s;
    }
    #[cfg(feature = "leak-count")]
    crate::leak_count::note_append();
    s
}

/// Make room for `new_len` bytes in the uniquely owned `s`, growing by half as much again so that
/// repeated appends cost linear time. The spare capacity is the allocator's usable size, so the
/// header needs no capacity field.
unsafe fn string_reserve(s: *mut LinString, new_len: u32) -> *mut LinString {
    let old_size = HEADER_SIZE + (*s).len as usize;
    let need = HEADER_SIZE + new_len as usize;
    let usable = usable_size(s as *const u8, old_size);
    if need <= usable {
        return s;
    }
    // The leak-count runtime accounts bytes by layout, so it keeps allocations exact.
    let size = if cfg!(feature = "leak-count") { need } else { need.max(usable + usable / 2) };
    let layout = Layout::from_size_align_unchecked(old_size, HEADER_ALIGN);
    let ptr = std::alloc::realloc(s as *mut u8, layout, size) as *mut LinString;
    if ptr.is_null() {
        std::alloc::handle_alloc_error(Layout::from_size_align_unchecked(size, HEADER_ALIGN));
    }
    ptr
}

#[cfg(all(feature = "mimalloc-allocator", not(feature = "leak-count")))]
#[inline]
unsafe fn usable_size(p: *const u8, _size: usize) -> usize {
    extern "C" {
        fn mi_usable_size(p: *const std::ffi::c_void) -> usize;
    }
    mi_usable_size(p as *const std::ffi::c_void)
}

#[cfg(feature = "leak-count")]
#[inline]
unsafe fn usable_size(_p: *const u8, size: usize) -> usize {
    size
}

#[cfg(all(not(feature = "mimalloc-allocator"), not(feature = "leak-count"), target_os = "linux"))]
#[inline]
unsafe fn usable_size(p: *const u8, _size: usize) -> usize {
    libc::malloc_usable_size(p as *mut libc::c_void)
}

#[cfg(all(not(feature = "mimalloc-allocator"), not(feature = "leak-count"), not(target_os = "linux")))]
#[inline]
unsafe fn usable_size(_p: *const u8, size: usize) -> usize {
    size
}

/// Number of Unicode codepoints in `s`: counts every byte that is not a UTF-8 continuation byte.
/// A branch-free byte scan that the compiler vectorizes; use `lin_string_byte_length` for the O(1)
/// byte count.
#[no_mangle]
pub unsafe extern "C" fn lin_string_length(s: *const LinString) -> i32 {
    // A short string's state is computed once and kept, so asking again is a load and a test.
    if LinString::is_ascii_cached(s, (*s).len <= SHORT_CACHED_LEN) == Some(true) {
        return (*s).len as i32;
    }
    let bytes = std::slice::from_raw_parts((*s).data.as_ptr(), (*s).len as usize);
    if bytes.len() > CURSOR_MIN_LEN {
        return long_length(s);
    }
    scan_length(bytes)
}

#[inline]
fn scan_length(bytes: &[u8]) -> i32 {
    // `is_ascii` checks a word at a time, so an ASCII string (the common case) costs a few instructions.
    if bytes.is_ascii() {
        return bytes.len() as i32;
    }
    count_codepoints(bytes) as i32
}

/// Out of line so that the short and the known-ASCII cases need no stack frame.
#[inline(never)]
unsafe fn long_length(s: *const LinString) -> i32 {
    let len = (*s).len as usize;
    match LinString::ascii_known(s, len) {
        Some(true) => len as i32,
        Some(false) => with_cursor(s, |bytes, cursor| cursor.count(bytes)) as i32,
        None => scan_length(std::slice::from_raw_parts((*s).data.as_ptr(), len)),
    }
}

/// Number of UTF-8 codepoints in `bytes`: every byte that is not a continuation byte (`10xxxxxx`),
/// counted eight at a time.
#[inline]
fn count_codepoints(bytes: &[u8]) -> usize {
    const LOW: u64 = 0x0101_0101_0101_0101;
    let mut chunks = bytes.chunks_exact(8);
    let mut cont = 0usize;
    for c in &mut chunks {
        let w = u64::from_le_bytes(c.try_into().unwrap());
        // bit 7 set and bit 6 clear marks a continuation byte
        cont += (((w >> 7) & !(w >> 6)) & LOW).count_ones() as usize;
    }
    for &b in chunks.remainder() {
        cont += ((b & 0xC0) == 0x80) as usize;
    }
    bytes.len() - cont
}

/// The byte offset of character `n` (from 0) of the UTF-8 in `bytes`, or `bytes.len()` when it has no
/// such character. Character starts are counted eight bytes at a time.
#[inline]
fn byte_of_char(bytes: &[u8], mut n: usize) -> usize {
    const LOW: u64 = 0x0101_0101_0101_0101;
    let len = bytes.len();
    if n >= len {
        return len;
    }
    // Byte `i` of the result is the number of characters starting in bytes `0..=i` of `w`.
    let starts_through = |w: u64| ((((w >> 7) & !(w >> 6)) & LOW) ^ LOW).wrapping_mul(LOW);
    // The first byte whose count exceeds `n`, for `n` below the count of the last.
    let nth = |through: u64, n: usize| {
        ((through + (0x7F - n as u64) * LOW) & (0x80 * LOW)).trailing_zeros() as usize / 8
    };
    let word = |at: usize| u64::from_le_bytes(bytes[at..at + 8].try_into().unwrap());
    let mut at = 0;
    while at + 8 <= len {
        let through = starts_through(word(at));
        let count = (through >> 56) as usize;
        if n < count {
            return at + nth(through, n);
        }
        n -= count;
        at += 8;
    }
    if at == len {
        return len;
    }
    // The last bytes, with zeros (which count as characters, past the end) above them.
    let tail = if len >= 8 {
        word(len - 8) >> (8 * (at + 8 - len))
    } else {
        bytes.iter().rev().fold(0, |w, &b| w << 8 | u64::from(b))
    };
    let through = starts_through(tail);
    if n < (through >> 56) as usize {
        (at + nth(through, n)).min(len)
    } else {
        len
    }
}

/// Number of UTF-8 bytes in `s`, O(1).
#[no_mangle]
pub unsafe extern "C" fn lin_string_byte_length(s: *const LinString) -> i32 {
    (*s).len as i32
}

#[no_mangle]
pub unsafe extern "C" fn lin_string_eq(a: *const LinString, b: *const LinString) -> bool {
    // Null-safe, matching lin_object_eq / lin_array_eq: a Lin `null` is a null pointer,
    // and `"s" == null` / `s != null` must be a plain false — not a deref crash. Two nulls
    // are equal (both the absent value); a string vs null is unequal.
    if a == b { return true; }
    if a.is_null() || b.is_null() { return false; }
    if (*a).len != (*b).len {
        return false;
    }
    let a_slice = std::slice::from_raw_parts((*a).data.as_ptr(), (*a).len as usize);
    let b_slice = std::slice::from_raw_parts((*b).data.as_ptr(), (*b).len as usize);
    if a_slice.len() > 16 {
        a_slice == b_slice
    } else {
        crate::map::bytes_eq(a_slice, b_slice)
    }
}

/// The byte range `[start, end)` of a byte-offset slice: negative offsets count from the end,
/// out-of-range offsets clamp, a reversed range is empty.
#[inline]
fn byte_slice_range(len: i32, start: i32, end: i32) -> (usize, usize) {
    let start = if start < 0 { start + len } else { start };
    let end = if end < 0 { end + len } else { end };
    let start = start.clamp(0, len) as usize;
    let end = end.clamp(0, len) as usize;
    (start, end.max(start))
}

/// A fresh string holding bytes `[start, end)` of `s`.
unsafe fn byte_slice_alloc(s: *const LinString, start: usize, end: usize) -> *mut LinString {
    let slice_len = end - start;
    // A one-byte ASCII slice is the shared immortal one-character string: no allocation, no free.
    if slice_len == 1 {
        let b = *(*s).data.as_ptr().add(start);
        if b < 128 {
            return ascii_char_str(b);
        }
    }
    // Every payload byte is overwritten below.
    let ptr = string_alloc_uninit(slice_len);
    if slice_len > 0 {
        std::ptr::copy_nonoverlapping(
            (*s).data.as_ptr().add(start),
            (*ptr).data.as_mut_ptr(),
            slice_len,
        );
    }
    ptr
}

/// The byte range of the codepoint substring `[start, end)` of `s` (negative indices count from the
/// codepoint end). In a string not known to be non-ASCII, non-negative bounds scan only the prefix up
/// to `end`.
#[inline]
unsafe fn codepoint_slice_range(s: *const LinString, start: i32, end: i32) -> (usize, usize) {
    if start >= 0 && end >= start && end as u32 <= (*s).len && LinString::is_ascii_cached(s, false) == Some(true) {
        return (start as usize, end as usize);
    }
    codepoint_slice_range_scan(s, start, end)
}

/// [`codepoint_slice_range`] for a string not known to be ASCII, or indices that need resolving.
#[inline(never)]
unsafe fn codepoint_slice_range_scan(s: *const LinString, start: i32, end: i32) -> (usize, usize) {
    let bytes = std::slice::from_raw_parts((*s).data.as_ptr(), (*s).len as usize);
    let nonneg = start >= 0 && end >= 0;
    let scan_len = if nonneg { (end as usize).min(bytes.len()) } else { bytes.len() };
    let ascii_prefix = match LinString::ascii_known(s, scan_len) {
        Some(known) => known,
        None => bytes[..scan_len].is_ascii(),
    };
    if ascii_prefix {
        return byte_slice_range((*s).len as i32, start, end);
    }
    if bytes.len() > CURSOR_MIN_LEN {
        if let Some(range) = cursor_range(s, start, end, scan_len) {
            return range;
        }
    }
    if bytes.len() <= SHORT_HASHED_LEN && LinString::load_hash(s) == 0 {
        record_ascii_state(s);
    }
    let n = if nonneg { i32::MAX } else { count_codepoints(bytes) as i32 };
    let start = (if start < 0 { start + n } else { start }).clamp(0, n) as usize;
    let end = (if end < 0 { end + n } else { end }).clamp(0, n) as usize;
    let b0 = byte_of_char(bytes, start);
    let b1 = b0 + byte_of_char(&bytes[b0..], end.saturating_sub(start));
    (b0, b1)
}

/// `codepoint_slice_range` through a cursor, `None` when `s` has none.
#[inline(never)]
unsafe fn cursor_range(s: *const LinString, start: i32, end: i32, scan_len: usize) -> Option<(usize, usize)> {
    if !uses_cursor(s, scan_len) {
        return None;
    }
    Some(with_cursor(s, |bytes, cursor| {
        let n = if start >= 0 && end >= 0 { i64::MAX } else { cursor.count(bytes) as i64 };
        let clamp = |i: i32| (if i < 0 { i as i64 + n } else { i as i64 }).clamp(0, n.min(COUNT_UNKNOWN as i64 - 1)) as u32;
        let start = clamp(start);
        let end = clamp(end).max(start);
        let b0 = cursor.seek(bytes, start);
        // A stale cursor can answer the two seeks inconsistently.
        let b1 = cursor.seek(bytes, end).max(b0);
        (b0, b1)
    }))
}

/// The text of the codepoint substring `[start, end)` of `s`, borrowed from `s`: the bytes
/// `lin_string_slice` would copy, without the copy.
pub(crate) unsafe fn codepoint_slice_str<'a>(s: *const LinString, start: i32, end: i32) -> &'a str {
    // In a string known to be ASCII, bounds inside it are the byte range itself.
    let inside = 0 <= start && start <= end && end as u32 <= (*s).len;
    let (b0, b1) = if inside && LinString::is_ascii_cached(s, false) == Some(true) {
        (start as usize, end as usize)
    } else {
        codepoint_slice_range(s, start, end)
    };
    std::str::from_utf8_unchecked(std::slice::from_raw_parts((*s).data.as_ptr().add(b0), b1 - b0))
}

/// Substring by Unicode CODEPOINT indices; negative indices count from the codepoint end.
/// ASCII strings take a direct byte-offset path.
#[no_mangle]
pub unsafe extern "C" fn lin_string_slice(
    s: *const LinString,
    start: i32,
    end: i32,
) -> *mut LinString {
    let (b0, b1) = codepoint_slice_range(s, start, end);
    byte_slice_alloc(s, b0, b1)
}

/// Substring by UTF-8 BYTE offsets (negative offsets count from the byte end). For byte-oriented
/// callers that scan with `lin_string_byte_at`; an offset inside a character is an error. Codegen
/// does the same cut itself for a slice used only as a map key.
#[no_mangle]
pub unsafe extern "C-unwind" fn lin_string_byte_slice(
    s: *const LinString,
    start: i32,
    end: i32,
) -> *mut LinString {
    let (b0, b1) = checked_byte_range(s, start, end);
    byte_slice_alloc(s, b0, b1)
}

/// The errors of [`lin_string_byte_slice`] without its String, for a map key codegen cut itself
/// and did not find.
#[no_mangle]
pub unsafe extern "C-unwind" fn lin_string_check_slice(s: *const LinString, start: i32, end: i32) {
    checked_byte_range(s, start, end);
}

/// The bytes `lin_string_byte_slice` takes, both ends between characters.
unsafe fn checked_byte_range(s: *const LinString, start: i32, end: i32) -> (usize, usize) {
    let (b0, b1) = byte_slice_range((*s).len as i32, start, end);
    let bytes = std::slice::from_raw_parts((*s).data.as_ptr(), (*s).len as usize);
    let inside = |at: usize| bytes.get(at).is_some_and(|&b| b & 0xC0 == 0x80);
    if inside(b0) || inside(b1) {
        offset_inside_a_character(if inside(b0) { b0 } else { b1 }, start, end);
    }
    (b0, b1)
}

#[cold]
#[inline(never)]
fn offset_inside_a_character(at: usize, start: i32, end: i32) -> ! {
    crate::fault::runtime_fault(&format!(
        "Runtime error: substringBytes: offset {at} is inside a character (start = {start}, end = {end})"
    ))
}

/// The byte at codepoint index `index` when the string is ASCII up to that point (so codepoint
/// and byte indices coincide); `None` if the caller must take the general UTF-8 walk (or the
/// index is out of range, which the slow path also handles).
#[inline]
unsafe fn ascii_byte_at(s: *const LinString, index: i32) -> Option<u8> {
    let bytes = std::slice::from_raw_parts((*s).data.as_ptr(), (*s).len as usize);
    if index >= 0 {
        let i = index as usize;
        if i >= bytes.len() {
            return None;
        }
        match LinString::ascii_known(s, i + 1) {
            Some(true) => Some(bytes[i]),
            // Counting to the character costs no more than scanning the prefix would.
            Some(false) => None,
            _ if bytes[..=i].is_ascii() => Some(bytes[i]),
            _ => None,
        }
    } else if match LinString::ascii_known(s, bytes.len()) {
        Some(known) => known,
        None => bytes.is_ascii(),
    } {
        let i = bytes.len() as i64 + index as i64;
        if i >= 0 { Some(bytes[i as usize]) } else { None }
    } else {
        None
    }
}

/// A short string recorded as not ASCII: its characters are found by counting, with nothing to try
/// first.
#[inline(always)]
unsafe fn counts_from_start(s: *const LinString) -> bool {
    (*s).len as usize <= CURSOR_MIN_LEN
        && lin_common::hash::ascii_state(LinString::load_hash(s)) == lin_common::hash::ASCII_STATE_NON_ASCII
}

/// The codepoint at `index` (negative counts from the end), `None` when out of range, found by
/// counting from the start. A short string's ASCII state is recorded, so that the next read comes
/// straight here, or goes to a cursor.
#[inline(never)]
unsafe fn counted_char(s: *const LinString, index: i32) -> Option<char> {
    if (*s).len as usize <= SHORT_HASHED_LEN && LinString::load_hash(s) == 0 {
        record_ascii_state(s);
    }
    let bytes = std::slice::from_raw_parts((*s).data.as_ptr(), (*s).len as usize);
    let n = if index < 0 { index_from_end(bytes, index)? } else { index as usize };
    let at = byte_of_char(bytes, n);
    let lead = *bytes.get(at)?;
    if lead.is_ascii() {
        return Some(lead as char);
    }
    decode_at(bytes, at, char_width(lead))
}

#[cold]
#[inline(never)]
unsafe fn record_ascii_state(s: *const LinString) {
    LinString::get_or_init_hash(s);
}

/// The character index a negative `index` stands for, `None` when it is before the start.
#[inline(never)]
fn index_from_end(bytes: &[u8], index: i32) -> Option<usize> {
    usize::try_from(count_codepoints(bytes) as i64 + i64::from(index)).ok()
}

/// The string of the one character `c`: the shared immortal one when it is ASCII.
unsafe fn char_string(c: char) -> *mut LinString {
    if c.is_ascii() {
        return ascii_char_str(c as u8);
    }
    let mut buf = [0u8; 4];
    let encoded = c.encode_utf8(&mut buf);
    lin_string_from_bytes(encoded.as_ptr(), encoded.len())
}

/// Return the single-character string at Unicode code-point index `index`.
/// A negative `index` counts from the end (codepoint-wise): -1 is the last codepoint.
/// Returns "" for out-of-range indices. O(1) on an all-ASCII string once its ASCII state is
/// cached (see `LinString::ascii_known`); on others the characters before `index` are counted, or
/// on a long string those since its cursor's position.
/// Matches the codepoint indexing of `lin_string_char_code` / `std/string.charCode`.
#[no_mangle]
pub unsafe extern "C-unwind" fn lin_string_char_at(s: *const LinString, index: i32) -> *mut LinString {
    let c = if counts_from_start(s) {
        counted_char(s, index)
    } else if let Some(c) = cursor_step(s, index) {
        Some(c)
    } else if let Some(b) = ascii_byte_at(s, index) {
        // Codepoint index == byte index where the prefix through `index` is ASCII.
        return ascii_char_str(b);
    } else if let Some(found) = cursor_char(s, index) {
        found
    } else {
        counted_char(s, index)
    };
    match c {
        Some(c) => char_string(c),
        None => lin_string_alloc(0),
    }
}

/// Return the Unicode code point at CHAR index `index`. Returns -1 if OOB.
/// A negative `index` counts from the end (codepoint-wise): -1 is the last codepoint.
/// Costs as `lin_string_char_at` does. `lin_string_byte_at` (exposed as `std/string.byteAt`) is O(1)
/// unconditionally.
#[no_mangle]
pub unsafe extern "C-unwind" fn lin_string_char_code(s: *const LinString, index: i32) -> i32 {
    if counts_from_start(s) {
        return counted_char(s, index).map_or(-1, |c| c as i32);
    }
    if let Some(c) = cursor_step(s, index) {
        return c as i32;
    }
    if let Some(b) = ascii_byte_at(s, index) {
        return b as i32;
    }
    let c = match cursor_char(s, index) {
        Some(found) => found,
        None => counted_char(s, index),
    };
    c.map_or(-1, |c| c as i32)
}

/// Whether every index in `start..end` can be read straight from the string's bytes: it is all ASCII
/// and the range is inside it. Scanning the string to find out is worth it when the loop asking reads
/// a good part of it.
#[no_mangle]
pub unsafe extern "C" fn lin_string_ascii_covers(s: *const LinString, start: i32, end: i32) -> bool {
    // An empty range reads nothing, and the string may be a `val` not yet initialised.
    if start < 0 || end <= start || s.is_null() {
        return false;
    }
    let len = (*s).len as usize;
    if end as usize > len {
        return false;
    }
    LinString::is_ascii_cached(s, (end - start) as usize >= len / 4) == Some(true)
}

/// Return the raw UTF-8 BYTE at byte index `index` (0..len), or -1 if OOB / negative.
/// O(1) — a direct indexed load from the string's byte buffer (same byte-index space as
/// `lin_string_char_at`). This is the primitive that makes Lin-side string scanning viable:
/// indexing `0..length(s)` with `byteAt` is O(n) total, whereas `charCode` (codepoint-indexed)
/// is O(n) per call on non-ASCII text. For pure-ASCII text `byteAt(s,i) == charCode(s,i)`.
/// Inlined in codegen (see codegen/intrinsics.rs) so the per-byte cost is a single load, not a
/// non-inlinable staticlib call — the same lever as the flat-array-read inlining (PERFORMANCE.md § Combinator inlining and fusion).
#[no_mangle]
pub unsafe extern "C" fn lin_string_byte_at(s: *const LinString, index: i32) -> i32 {
    if s.is_null() || index < 0 || index >= (*s).len as i32 {
        return -1;
    }
    *(*s).data.as_ptr().add(index as usize) as i32
}

/// Create a single-character string from a Unicode code point. Returns "" for invalid code points.
#[no_mangle]
pub unsafe extern "C" fn lin_string_from_char_code(code: i32) -> *mut LinString {
    if code < 0 {
        return lin_string_from_bytes(b"".as_ptr(), 0);
    }
    match char::from_u32(code as u32) {
        None => lin_string_from_bytes(b"".as_ptr(), 0),
        Some(c) => {
            let mut buf = [0u8; 4];
            let s = c.encode_utf8(&mut buf);
            lin_string_from_bytes(s.as_ptr(), s.len())
        }
    }
}

/// Lexicographic comparison. Returns -1, 0, or 1.
#[no_mangle]
pub unsafe extern "C" fn lin_string_cmp(a: *const LinString, b: *const LinString) -> i32 {
    let a_bytes = std::slice::from_raw_parts((*a).data.as_ptr(), (*a).len as usize);
    let b_bytes = std::slice::from_raw_parts((*b).data.as_ptr(), (*b).len as usize);
    match a_bytes.cmp(b_bytes) {
        std::cmp::Ordering::Less => -1,
        std::cmp::Ordering::Equal => 0,
        std::cmp::Ordering::Greater => 1,
    }
}

// Numeric -> string conversions

// Immortal small-int `toString` cache.
//
// `lin_int_to_string` is on the hot path of any loop that builds string keys
// (`"k${toString(i)}"`, RAPTOR's `dateKey`/`dowKey`), where the SAME small integers stringify
// over and over. Each call otherwise heap-allocates a fresh `LinString`. We pre-build one
// immortal `LinString` per integer in the same `[SMALL_INT_MIN, SMALL_INT_MAX)` window the
// scalar-box cache uses (`crate::tagged`), and return that shared pointer instead of allocating.
//
// SAFETY CONTRACT — identical to interned string literals (see `IMMORTAL_RC`): each cached
// string is allocated once with refcount `IMMORTAL_RC`, so both `lin_string_inc_ref` and
// `lin_string_release` no-op on it. It is never mutated and never freed, so returning the same
// pointer to many owners (including across worker threads) is benign — the same basis as the
// literal cache and `Frozen<T>`. The bytes are immutable decimal digits with no heap payload,
// so never freeing them leaks nothing.
//
// Lazily built on first use via `OnceLock` (a `LinString` is a heap allocation, so it can't be
// a compile-time `static` like the plain-data box cache). The raw pointers are wrapped in a
// `Send`/`Sync` newtype: sound precisely because the targets are immortal + immutable.
use std::sync::OnceLock;
struct IntStrCache(Vec<*mut LinString>);
// SAFETY: every pointer targets an immortal, immutable LinString (refcount = IMMORTAL_RC);
// nothing ever writes through them or frees them, so sharing across threads cannot race.
unsafe impl Sync for IntStrCache {}
unsafe impl Send for IntStrCache {}

static INT_STR_CACHE: OnceLock<IntStrCache> = OnceLock::new();

#[cfg(feature = "leak-count")]
fn immortal_scope<R>(f: impl FnOnce() -> R) -> R {
    crate::leak_count::immortal(f)
}
#[cfg(not(feature = "leak-count"))]
#[inline(always)]
fn immortal_scope<R>(f: impl FnOnce() -> R) -> R {
    f()
}

fn int_str_cache() -> &'static IntStrCache {
    INT_STR_CACHE.get_or_init(|| immortal_scope(|| {
        let len = (crate::tagged::SMALL_INT_MAX - crate::tagged::SMALL_INT_MIN) as usize;
        let mut v = Vec::with_capacity(len);
        for i in 0..len {
            let n = crate::tagged::SMALL_INT_MIN + i as i64;
            let s = n.to_string();
            // SAFETY: lin_string_alloc returns a fresh, owned LinString of the right size.
            unsafe {
                let ptr = lin_string_alloc(s.len());
                (*ptr).refcount = IMMORTAL_RC;
                if !s.is_empty() {
                    std::ptr::copy_nonoverlapping(s.as_ptr(), (*ptr).data.as_mut_ptr(), s.len());
                }
                // Precompute hash so these strings are instantly usable as map keys.
                LinString::store_hash(ptr, string_hash_word(s.as_bytes()));
                v.push(ptr);
            }
        }
        IntStrCache(v)
    }))
}

// Immortal one-byte ASCII strings for `charAt`/`at`: same safety contract as `IntStrCache`
// (immortal refcount, immutable, never freed, benign to share across threads, hash precomputed).
struct AsciiStrCache([*mut LinString; 128], *mut LinString);
// SAFETY: every pointer targets an immortal, immutable LinString; nothing writes or frees them.
unsafe impl Sync for AsciiStrCache {}
unsafe impl Send for AsciiStrCache {}

static ASCII_STR_CACHE: OnceLock<AsciiStrCache> = OnceLock::new();

#[cold]
fn build_ascii_str_cache() -> AsciiStrCache {
    // SAFETY: as below, with no bytes to fill.
    let empty = unsafe {
        let ptr = lin_string_alloc(0);
        (*ptr).refcount = IMMORTAL_RC;
        LinString::store_hash(ptr, string_hash_word(&[]));
        ptr
    };
    let mut a = [std::ptr::null_mut(); 128];
    for (i, slot) in a.iter_mut().enumerate() {
        // SAFETY: lin_string_alloc returns a fresh, owned LinString of the right size.
        unsafe {
            let ptr = lin_string_alloc(1);
            (*ptr).refcount = IMMORTAL_RC;
            *(*ptr).data.as_mut_ptr() = i as u8;
            LinString::store_hash(ptr, string_hash_word(&[i as u8]));
            *slot = ptr;
        }
    }
    AsciiStrCache(a, empty)
}

/// The shared immortal one-character string for ASCII byte `b` (`b < 128`).
#[inline]
fn ascii_char_str(b: u8) -> *mut LinString {
    ASCII_STR_CACHE.get_or_init(|| immortal_scope(build_ascii_str_cache)).0[(b & 0x7f) as usize]
}

/// A string of `bytes`, which are UTF-8: the shared immortal one for no bytes or one ASCII
/// character, else a new one with a ref for the caller.
#[inline]
pub(crate) unsafe fn text_string(bytes: &[u8]) -> *mut LinString {
    match *bytes {
        [] => ASCII_STR_CACHE.get_or_init(|| immortal_scope(build_ascii_str_cache)).1,
        [byte] if byte < 128 => ascii_char_str(byte),
        _ => lin_string_from_bytes(bytes.as_ptr(), bytes.len()),
    }
}

#[no_mangle]
pub extern "C" fn lin_int_to_string(n: i64) -> *mut LinString {
    if n >= crate::tagged::SMALL_INT_MIN && n < crate::tagged::SMALL_INT_MAX {
        return int_str_cache().0[(n - crate::tagged::SMALL_INT_MIN) as usize];
    }
    lin_int_format(n)
}

/// A new string holding `n` in decimal.
#[no_mangle]
pub extern "C" fn lin_int_format(n: i64) -> *mut LinString {
    let len = dec_len_i64(n);
    // SAFETY: `write_i64_at` fills all `len` bytes of the fresh string.
    unsafe {
        let s = string_alloc_uninit(len);
        write_i64_at((*s).data.as_mut_ptr(), len, n);
        s
    }
}

#[no_mangle]
pub extern "C" fn lin_uint_to_string(n: u64) -> *mut LinString {
    let len = dec_len_u64(n);
    // SAFETY: `write_u64_at` fills all `len` bytes of the fresh string.
    unsafe {
        let s = string_alloc_uninit(len);
        write_u64_at((*s).data.as_mut_ptr(), len, n);
        s
    }
}

/// Capacity of `StackBuf`. Rust's `Display` for `f64` emits the FULL decimal expansion (not
/// scientific notation), so the longest `{}`-formatted `f64` is ~326 bytes (e.g. `f64::MIN` /
/// subnormals near `5e-324` render as `0.000…` with hundreds of fractional digits). 384 bytes
/// covers every finite `f64` and any `i64`/`{:.1}` form with slack; it must NEVER be exceeded
/// or output would silently truncate (a correctness bug, not just a perf miss).
const STACK_BUF_CAP: usize = 384;

/// A fixed-capacity stack buffer that implements `core::fmt::Write`, so `write!(buf, "{}", f)`
/// formats into it with no heap allocation. On the (impossible-for-the-numeric-inputs-here)
/// overflow path it silently stops appending; callers only feed integer/float formats that fit.
#[repr(C)]
struct StackBuf {
    len: usize,
    buf: std::mem::MaybeUninit<[u8; STACK_BUF_CAP]>,
}

impl StackBuf {
    #[inline]
    fn new() -> Self {
        StackBuf { buf: std::mem::MaybeUninit::uninit(), len: 0 }
    }
    #[inline]
    fn as_bytes(&self) -> &[u8] {
        // SAFETY: `buf[..len]` is exactly the prefix `write_str` has initialised.
        unsafe { std::slice::from_raw_parts(self.buf.as_ptr() as *const u8, self.len) }
    }
}

impl std::fmt::Write for StackBuf {
    #[inline]
    fn write_str(&mut self, s: &str) -> std::fmt::Result {
        let bytes = s.as_bytes();
        let end = self.len + bytes.len();
        if end <= STACK_BUF_CAP {
            // SAFETY: `end <= buf.len()`, so the destination range is in bounds.
            unsafe {
                std::ptr::copy_nonoverlapping(bytes.as_ptr(), (self.buf.as_mut_ptr() as *mut u8).add(self.len), bytes.len());
            }
            self.len = end;
        }
        Ok(())
    }
}

/// Float32 DISPLAY rule: a Float32 shows as the shortest decimal that round-trips at f32
/// precision (`0.1`, not the f64 widening `0.10000000149011612`). Used ONLY by display /
/// serialisation (the returned f64 is the shortest decimal re-parsed, never a stored value):
/// boxed Float32 scalars are exact (TAG_FLOAT32, f32 bits), so arithmetic/eq/cmp are unaffected.
pub fn f32_display_f64(f: f32) -> f64 {
    if !f.is_finite() { return f as f64; }
    use std::fmt::Write as _;
    let mut buf = StackBuf::new();
    let _ = write!(buf, "{:e}", f);
    std::str::from_utf8(buf.as_bytes()).ok().and_then(|s| s.parse::<f64>().ok()).unwrap_or(f as f64)
}

/// The `toString` rendering of an `f64`: integral values below 1e15 keep a `.0`.
#[inline]
fn fmt_f64_into(w: &mut impl std::fmt::Write, f: f64) {
    if f.fract() == 0.0 && f.abs() < 1e15 {
        if f == 0.0 {
            let _ = w.write_str(if f.is_sign_negative() { "-0.0" } else { "0.0" });
            return;
        }
        let mut tmp = [0u8; 24];
        let start = fmt_i64_into(f as i64, &mut tmp);
        // SAFETY: the buffer holds only ASCII digits and an optional sign.
        let _ = w.write_str(unsafe { std::str::from_utf8_unchecked(&tmp[start..]) });
        let _ = w.write_str(".0");
    } else {
        let _ = write!(w, "{}", f);
    }
}

/// Decimal digits of `n` written right-aligned into `out`; returns the start index.
#[inline]
fn fmt_u64_into(mut n: u64, out: &mut [u8; 24]) -> usize {
    let mut i = out.len();
    loop {
        i -= 1;
        out[i] = b'0' + (n % 10) as u8;
        n /= 10;
        if n == 0 {
            return i;
        }
    }
}

#[inline]
fn fmt_i64_into(n: i64, out: &mut [u8; 24]) -> usize {
    let mut i = fmt_u64_into(n.unsigned_abs(), out);
    if n < 0 {
        i -= 1;
        out[i] = b'-';
    }
    i
}

#[inline(always)]
fn dec_len_u64(n: u64) -> usize {
    n.checked_ilog10().map_or(1, |l| l as usize + 1)
}

#[inline(always)]
fn dec_len_i64(n: i64) -> usize {
    dec_len_u64(n.unsigned_abs()) + (n < 0) as usize
}

const DIGIT_PAIRS: &[u8; 200] = b"0001020304050607080910111213141516171819\
2021222324252627282930313233343536373839\
4041424344454647484950515253545556575859\
6061626364656667686970717273747576777879\
8081828384858687888990919293949596979899";

/// Write the `len`-byte decimal form of `n` (as sized by `dec_len_u64`) at `dst`.
#[inline(always)]
unsafe fn write_u64_at(dst: *mut u8, len: usize, mut n: u64) {
    let mut i = len;
    while n >= 100 {
        let r = (n % 100) as usize * 2;
        n /= 100;
        i -= 2;
        *dst.add(i) = DIGIT_PAIRS[r];
        *dst.add(i + 1) = DIGIT_PAIRS[r + 1];
    }
    if n >= 10 {
        let r = n as usize * 2;
        *dst.add(i - 2) = DIGIT_PAIRS[r];
        *dst.add(i - 1) = DIGIT_PAIRS[r + 1];
    } else {
        *dst.add(i - 1) = b'0' + n as u8;
    }
}

#[inline(always)]
unsafe fn write_i64_at(dst: *mut u8, len: usize, n: i64) {
    if n < 0 {
        *dst = b'-';
        write_u64_at(dst.add(1), len - 1, n.unsigned_abs());
    } else {
        write_u64_at(dst, len, n as u64);
    }
}

/// `toString` of a statically-typed Float32: shortest f32 round-trip decimal, `.0` kept.
#[no_mangle]
pub extern "C-unwind" fn lin_float32_to_string(f: f32) -> *mut LinString {
    lin_float_to_string(f32_display_f64(f))
}

#[no_mangle]
pub extern "C" fn lin_float_to_string(f: f64) -> *mut LinString {
    let mut buf = StackBuf::new();
    fmt_f64_into(&mut buf, f);
    let bytes = buf.as_bytes();
    unsafe { lin_string_from_bytes(bytes.as_ptr(), bytes.len()) }
}

#[no_mangle]
pub extern "C" fn lin_bool_to_string(b: bool) -> *mut LinString {
    let s = if b { "true" } else { "false" };
    unsafe { lin_string_from_bytes(s.as_ptr(), s.len()) }
}

#[no_mangle]
pub extern "C" fn lin_null_to_string() -> *mut LinString {
    unsafe { lin_string_from_bytes("null".as_ptr(), 4) }
}

// --- String manipulation functions ---

/// `str::trim`, deciding ASCII text by its bytes: only an end that reaches a byte outside ASCII needs
/// its characters decoded.
#[inline]
fn trim_text(text: &str) -> &str {
    let bytes = text.as_bytes();
    let space = |b: u8| b == b' ' || (b'\t'..=b'\r').contains(&b);
    let (mut from, mut to) = (0, bytes.len());
    while from < to && space(bytes[from]) {
        from += 1;
    }
    while to > from && space(bytes[to - 1]) {
        to -= 1;
    }
    if from < to && !(bytes[from].is_ascii() && bytes[to - 1].is_ascii()) {
        return text.trim();
    }
    &text[from..to]
}

/// One more owned reference to `s`, for a transform that leaves it as it is.
#[inline]
unsafe fn share_string(s: *const LinString) -> *mut LinString {
    let s = s as *mut LinString;
    rc_inc!(std::ptr::addr_of_mut!((*s).refcount));
    s
}

/// `part`, cut from `s`, as an owned string: `s` itself when nothing was cut off.
#[inline]
unsafe fn owned_part(s: *const LinString, part: &str) -> *mut LinString {
    if part.len() == (*s).len as usize {
        share_string(s)
    } else {
        lin_string_from_bytes(part.as_ptr(), part.len())
    }
}

/// A new string of `map` over each byte of the ASCII `st`, written once.
#[inline(always)]
unsafe fn ascii_mapped(st: &str, map: impl Fn(&u8) -> u8) -> *mut LinString {
    let out = string_alloc_uninit(st.len());
    let to = std::slice::from_raw_parts_mut((*out).data.as_mut_ptr().cast::<std::mem::MaybeUninit<u8>>(), st.len());
    for (to, from) in to.iter_mut().zip(st.as_bytes()) {
        to.write(map(from));
    }
    out
}

/// Whether any byte passes `test`, looked for a block at a time: with no exit inside a block, each
/// one is tested as vectors.
#[inline]
fn any_byte(bytes: &[u8], test: impl Fn(&u8) -> bool) -> bool {
    let mut blocks = bytes.chunks_exact(32);
    for block in &mut blocks {
        if block.iter().fold(false, |found, b| found | test(b)) {
            return true;
        }
    }
    blocks.remainder().iter().any(test)
}

/// `made` from `s` as an owned string: `s` itself when the two are equal.
#[inline]
unsafe fn owned_change(s: *const LinString, made: &str) -> *mut LinString {
    if made == (*s).as_str() {
        share_string(s)
    } else {
        string_of(made.as_bytes())
    }
}

#[no_mangle]
pub unsafe extern "C" fn lin_string_trim(s: *const LinString) -> *mut LinString {
    owned_part(s, trim_text((*s).as_str()))
}

#[no_mangle]
pub unsafe extern "C" fn lin_string_trim_start(s: *const LinString) -> *mut LinString {
    owned_part(s, (*s).as_str().trim_start())
}

#[no_mangle]
pub unsafe extern "C" fn lin_string_trim_end(s: *const LinString) -> *mut LinString {
    owned_part(s, (*s).as_str().trim_end())
}

/// Append the JSON-escaped, double-quoted representation of `st` to `out`.
/// Single source of truth for JSON string escaping, shared by `lin_json_escape` (the
/// string-only entry point used by std/test) and `lin_to_json` (the recursive value
/// serializer) so the two can never drift. Produces a valid JSON string literal.
fn push_json_escaped(out: &mut String, st: &str) {
    out.reserve(st.len() + 2);
    if st.len() <= SHORT_STRING && push_json_short(out, st.as_bytes()) {
        return;
    }
    out.push('"');
    let mut plain = 0;
    let mut i = 0;
    let bytes = st.as_bytes();
    while let Some(at) = json_escape_at(&bytes[i..]) {
        i += at;
        out.push_str(&st[plain..i]);
        match bytes[i] {
            b'"' => out.push_str("\\\""),
            b'\\' => out.push_str("\\\\"),
            b'\n' => out.push_str("\\n"),
            b'\r' => out.push_str("\\r"),
            b'\t' => out.push_str("\\t"),
            b => {
                use std::fmt::Write as _;
                let _ = write!(out, "\\u{:04x}", b);
            }
        }
        i += 1;
        plain = i;
    }
    out.push_str(&st[plain..]);
    out.push('"');
}

pub(crate) const SHORT_STRING: usize = 16;

/// Quote a string of at most [`SHORT_STRING`] bytes that needs no escape, in one pass of fixed-size
/// loads and stores; false, leaving `out` as it was, if it needs one. `out` has room for it.
#[inline]
pub(crate) fn push_json_short(out: &mut String, bytes: &[u8]) -> bool {
    let len = bytes.len();
    debug_assert!(len <= SHORT_STRING && out.capacity() - out.len() >= len + 2);
    // SAFETY: the caller reserved `len + 2` bytes, every store is within them, and the length is only
    // advanced over a whole quoted copy of a `str`, which is UTF-8.
    unsafe {
        let buf = out.as_mut_vec();
        let at = buf.as_mut_ptr().add(buf.len());
        let (src, dst) = (bytes.as_ptr(), at.add(1));
        // Two loads that overlap in the middle cover any length from one to two words.
        let clean = if len >= 8 {
            let (a, b) = (src.cast::<u64>().read_unaligned(), src.add(len - 8).cast::<u64>().read_unaligned());
            dst.cast::<u64>().write_unaligned(a);
            dst.add(len - 8).cast::<u64>().write_unaligned(b);
            json_escapes(u64::from_le(a)) | json_escapes(u64::from_le(b)) == 0
        } else if len >= 4 {
            let (a, b) = (src.cast::<u32>().read_unaligned(), src.add(len - 4).cast::<u32>().read_unaligned());
            dst.cast::<u32>().write_unaligned(a);
            dst.add(len - 4).cast::<u32>().write_unaligned(b);
            json_escapes(u64::from(a) | u64::from(b) << 32) == 0
        } else if len > 0 {
            let (a, b, c) = (*src, *src.add(len / 2), *src.add(len - 1));
            *dst = a;
            *dst.add(len / 2) = b;
            *dst.add(len - 1) = c;
            // The unused bytes are spaces, which need no escape.
            json_escapes(0x2020_2020_2000_0000 | u64::from(a) | u64::from(b) << 8 | u64::from(c) << 16) == 0
        } else {
            true
        };
        if clean {
            *at = b'"';
            *at.add(len + 1) = b'"';
            buf.set_len(buf.len() + len + 2);
        }
        clean
    }
}

/// Non-zero if a byte of `w` must be escaped in JSON (a control byte, `"` or `\`). The lowest set bit
/// is in the first such byte.
#[inline]
fn json_escapes(w: u64) -> u64 {
    const ONES: u64 = 0x0101_0101_0101_0101;
    const HIGH: u64 = ONES * 0x80;
    // The high bit of each byte below `n` (n <= 128) is set; bytes above the first may be too.
    let below = |w: u64, n: u8| w.wrapping_sub(ONES * u64::from(n)) & !w & HIGH;
    below(w, 0x20) | below(w ^ (ONES * u64::from(b'"')), 1) | below(w ^ (ONES * u64::from(b'\\')), 1)
}

/// The index of the first byte JSON must escape (a control byte, `"` or `\`), sixteen bytes a step.
#[inline]
pub(crate) fn json_escape_at(bytes: &[u8]) -> Option<usize> {
    let mut i = 0;
    while let Some(block) = bytes[i..].first_chunk::<16>() {
        if let Some(at) = json_escape_in_block(block) {
            return Some(i + at);
        }
        i += 16;
    }
    json_escape_in_tail(&bytes[i..]).map(|at| i + at)
}

#[cfg(target_arch = "x86_64")]
#[inline]
fn json_escape_in_block(block: &[u8; 16]) -> Option<usize> {
    use std::arch::x86_64::*;
    // SAFETY: SSE2 is part of x86-64, and the load is of the sixteen bytes of `block`.
    let hit = unsafe {
        let v = _mm_loadu_si128(block.as_ptr().cast());
        // A byte is a control byte if it is the lesser of itself and 0x1f.
        let control = _mm_cmpeq_epi8(_mm_min_epu8(v, _mm_set1_epi8(0x1f)), v);
        let quote = _mm_cmpeq_epi8(v, _mm_set1_epi8(b'"' as i8));
        let backslash = _mm_cmpeq_epi8(v, _mm_set1_epi8(b'\\' as i8));
        _mm_movemask_epi8(_mm_or_si128(control, _mm_or_si128(quote, backslash)))
    };
    (hit != 0).then(|| hit.trailing_zeros() as usize)
}

#[cfg(target_arch = "aarch64")]
#[inline]
fn json_escape_in_block(block: &[u8; 16]) -> Option<usize> {
    use std::arch::aarch64::*;
    // SAFETY: NEON is part of AArch64, and the load is of the sixteen bytes of `block`.
    let hit = unsafe {
        let v = vld1q_u8(block.as_ptr());
        let control = vcltq_u8(v, vdupq_n_u8(0x20));
        let quote = vceqq_u8(v, vdupq_n_u8(b'"'));
        let backslash = vceqq_u8(v, vdupq_n_u8(b'\\'));
        let any = vorrq_u8(control, vorrq_u8(quote, backslash));
        // Four bits of the result for each byte of the block.
        vget_lane_u64(vreinterpret_u64_u8(vshrn_n_u16(vreinterpretq_u16_u8(any), 4)), 0)
    };
    (hit != 0).then(|| hit.trailing_zeros() as usize / 4)
}

#[cfg(not(any(target_arch = "x86_64", target_arch = "aarch64")))]
#[inline]
fn json_escape_in_block(block: &[u8; 16]) -> Option<usize> {
    json_escape_in_tail(block)
}

/// [`json_escape_at`] for the bytes short of a block, eight bytes a step.
#[inline]
fn json_escape_in_tail(bytes: &[u8]) -> Option<usize> {
    let mut chunks = bytes.chunks_exact(8);
    let mut i = 0;
    for chunk in &mut chunks {
        let w = u64::from_le_bytes(chunk.try_into().unwrap());
        let hit = json_escapes(w);
        if hit != 0 {
            return Some(i + hit.trailing_zeros() as usize / 8);
        }
        i += 8;
    }
    chunks.remainder().iter().position(|&b| b < 0x20 || b == b'"' || b == b'\\').map(|at| i + at)
}

fn push_json_int(out: &mut String, n: impl itoa::Integer) {
    out.push_str(itoa::Buffer::new().format(n));
}

/// Escape a string and wrap it in double quotes, producing a valid JSON string literal.
#[no_mangle]
pub unsafe extern "C-unwind" fn lin_json_escape(s: *const LinString) -> *mut LinString {
    let st = (*s).as_str();
    let mut out = String::with_capacity(st.len() + 2);
    push_json_escaped(&mut out, st);
    string_of(out.as_bytes())
}

#[no_mangle]
pub unsafe extern "C-unwind" fn lin_string_to_upper(s: *const LinString) -> *mut LinString {
    let st = (*s).as_str();
    if !st.is_ascii() {
        return owned_change(s, &st.to_uppercase());
    }
    if !any_byte(st.as_bytes(), u8::is_ascii_lowercase) {
        return share_string(s);
    }
    ascii_mapped(st, u8::to_ascii_uppercase)
}

#[no_mangle]
pub unsafe extern "C-unwind" fn lin_string_to_lower(s: *const LinString) -> *mut LinString {
    let st = (*s).as_str();
    if !st.is_ascii() {
        return owned_change(s, &st.to_lowercase());
    }
    if !any_byte(st.as_bytes(), u8::is_ascii_uppercase) {
        return share_string(s);
    }
    ascii_mapped(st, u8::to_ascii_lowercase)
}

/// Codepoint index of the first occurrence of `needle` in `s`, or -1.
#[no_mangle]
pub unsafe extern "C" fn lin_string_index_of(s: *const LinString, needle: *const LinString) -> i32 {
    let st = (*s).as_str();
    let nd = (*needle).as_str();
    match find_bytes(st, nd) {
        Some(i) => byte_to_cp(s, st, i),
        None => -1,
    }
}

#[no_mangle]
pub unsafe extern "C" fn lin_string_last_index_of(s: *const LinString, needle: *const LinString) -> i32 {
    let st = (*s).as_str();
    let nd = (*needle).as_str();
    match rfind_bytes(st, nd) {
        Some(byte_pos) => byte_to_cp(s, st, byte_pos),
        None => -1,
    }
}

/// Byte offset of the first occurrence of `needle` in `s`, or -1. O(1) extra work over the search,
/// for callers that only test presence or work in bytes.
#[no_mangle]
pub unsafe extern "C" fn lin_string_find_byte(s: *const LinString, needle: *const LinString) -> i32 {
    match find_bytes((*s).as_str(), (*needle).as_str()) {
        Some(i) => i as i32,
        None => -1,
    }
}

/// The search behind `contains` and `indexOf`. A short haystack is scanned in place: setting up a
/// searcher, `memchr` included, costs more than the search.
#[inline]
fn find_bytes(haystack: &str, needle: &str) -> Option<usize> {
    let (h, n) = (haystack.as_bytes(), needle.as_bytes());
    match n {
        [byte] if h.len() <= SHORT_HAYSTACK_ONE_BYTE => h.iter().position(|b| b == byte),
        _ if h.len() > SHORT_HAYSTACK && h.len() <= PAIR_HAYSTACK && (2..=PAIR_NEEDLE).contains(&n.len()) => {
            find_pair(h, n)
        }
        _ => find_bytes_general(h, n),
    }
}

/// Out of line, so that the one-byte scan of a short string does not pay for the searchers' frame.
#[inline(never)]
fn find_bytes_general(h: &[u8], n: &[u8]) -> Option<usize> {
    if let [byte] = n {
        return memchr::memchr(*byte, h);
    }
    if h.len() > SHORT_HAYSTACK {
        return memchr::memmem::find(h, n);
    }
    if n.is_empty() {
        return Some(0);
    }
    if n.len() > h.len() {
        return None;
    }
    let (first, rest) = (n[0], &n[1..]);
    let mut from = 0;
    loop {
        let at = from + h[from..=h.len() - n.len()].iter().position(|&b| b == first)?;
        if rest.is_empty() || &h[at + 1..at + n.len()] == rest {
            return Some(at);
        }
        if at == h.len() - n.len() {
            return None;
        }
        from = at + 1;
    }
}

/// The longest haystack and needle [`find_pair`] searches: past either, `memmem`'s preprocessing
/// pays for itself, and it bounds the cost of a text that keeps nearly matching.
const PAIR_HAYSTACK: usize = 512;
const PAIR_NEEDLE: usize = 8;

/// A SIMD scan for two of the needle's bytes, each hit compared in full. It costs far less to set up
/// than a `memmem` searcher.
#[inline(never)]
fn find_pair(h: &[u8], n: &[u8]) -> Option<usize> {
    #[cfg(target_arch = "x86_64")]
    use memchr::arch::x86_64::sse2::packedpair::Finder;
    #[cfg(target_arch = "aarch64")]
    use memchr::arch::aarch64::neon::packedpair::Finder;
    #[cfg(any(target_arch = "x86_64", target_arch = "aarch64"))]
    if let Some(finder) = Finder::new(n).filter(|f| h.len() >= f.min_haystack_len()) {
        return finder.find(h, n);
    }
    memchr::memmem::find(h, n)
}

const SHORT_HAYSTACK: usize = 32;
/// `memchr` pays for its setup sooner than a substring searcher does.
const SHORT_HAYSTACK_ONE_BYTE: usize = 16;

/// `str::rfind` for strings.
fn rfind_bytes(haystack: &str, needle: &str) -> Option<usize> {
    match needle.as_bytes() {
        [byte] => memchr::memrchr(*byte, haystack.as_bytes()),
        [] => Some(haystack.len()),
        n if haystack.len() <= SHORT_REPLACE => {
            let h = haystack.as_bytes();
            // Positions where a match can start, narrowed to those with the first byte.
            let mut end = h.len().checked_sub(n.len())? + 1;
            while let Some(at) = h[..end].iter().rposition(|&b| b == n[0]) {
                if &h[at + 1..at + n.len()] == &n[1..] {
                    return Some(at);
                }
                end = at;
            }
            None
        }
        n => memchr::memmem::rfind(haystack.as_bytes(), n),
    }
}

/// Calls `found` with the byte offset of each occurrence of the non-empty `needle`, left to right
/// without overlaps, until it returns false.
fn each_match(haystack: &str, needle: &str, mut found: impl FnMut(usize) -> bool) {
    if haystack.len() > PAIR_HAYSTACK || needle.len() > PAIR_NEEDLE {
        // One searcher serves every occurrence.
        for at in memchr::memmem::find_iter(haystack.as_bytes(), needle.as_bytes()) {
            if !found(at) {
                return;
            }
        }
        return;
    }
    let mut from = 0;
    while let Some(at) = find_bytes(&haystack[from..], needle) {
        if !found(from + at) {
            return;
        }
        from += at + needle.len();
    }
}

/// How many match positions [`replace_matches`] keeps before it searches a second time.
const MATCHES_KEPT: usize = 16;

/// The longest haystack [`rfind_bytes`] searches in place. It bounds the cost of a plain search, which
/// is quadratic on repeated near-matches.
const SHORT_REPLACE: usize = 64;

/// `s` with every occurrence of the non-empty `needle` replaced by `with`, as an owned string built
/// in one allocation: `s` itself when `needle` does not occur.
unsafe fn replace_matches(s: *const LinString, needle: &str, with: &str) -> *mut LinString {
    let haystack = (*s).as_str();
    let Some(first) = find_bytes(haystack, needle) else {
        return share_string(s);
    };
    let rest = &haystack[first + needle.len()..];
    let mut kept = [0u32; MATCHES_KEPT];
    let mut count = 0;
    each_match(rest, needle, |at| {
        if count < MATCHES_KEPT {
            kept[count] = at as u32;
        }
        count += 1;
        true
    });
    let len = (count + 1)
        .checked_mul(with.len())
        .and_then(|added| added.checked_add(haystack.len() - (count + 1) * needle.len()))
        .unwrap_or(usize::MAX);
    checked_len(len);
    let made = string_alloc_uninit(len);
    let mut out = (*made).data.as_mut_ptr();
    let mut copied = 0;
    let mut replace_at = |at: usize| {
        let before = &haystack.as_bytes()[copied..at];
        std::ptr::copy_nonoverlapping(before.as_ptr(), out, before.len());
        out = out.add(before.len());
        std::ptr::copy_nonoverlapping(with.as_ptr(), out, with.len());
        out = out.add(with.len());
        copied = at + needle.len();
    };
    replace_at(first);
    let base = first + needle.len();
    if count <= MATCHES_KEPT {
        kept[..count].iter().for_each(|&at| replace_at(base + at as usize));
    } else {
        each_match(rest, needle, |at| {
            replace_at(base + at);
            true
        });
    }
    std::ptr::copy_nonoverlapping(haystack.as_ptr().add(copied), out, haystack.len() - copied);
    made
}

/// The longest string whose length computes and caches its ASCII state.
const SHORT_CACHED_LEN: u32 = 32;

/// Codepoint index of `byte_pos` within `st` (`byte_pos` must be a char boundary).
unsafe fn byte_to_cp(s: *const LinString, st: &str, byte_pos: usize) -> i32 {
    let ascii = match LinString::ascii_known(s, byte_pos) {
        Some(true) => true,
        Some(false) => false,
        None => st.as_bytes()[..byte_pos].is_ascii(),
    };
    if ascii { byte_pos as i32 } else { count_codepoints(&st.as_bytes()[..byte_pos]) as i32 }
}

/// Byte offset of codepoint index `cp` in `st`, or `st.len()` if past the end.
unsafe fn cp_to_byte(s: *const LinString, st: &str, cp: usize) -> usize {
    let ascii = match LinString::ascii_known(s, cp) {
        Some(true) => true,
        Some(false) => false,
        None => st.as_bytes()[..cp.min(st.len())].is_ascii(),
    };
    if ascii { cp.min(st.len()) } else { byte_of_char(st.as_bytes(), cp) }
}

/// Codepoint index of first occurrence of `needle` at or after codepoint index `from`. -1 if none.
#[no_mangle]
pub unsafe extern "C" fn lin_string_index_of_from(s: *const LinString, needle: *const LinString, from: i32) -> i32 {
    let st = (*s).as_str();
    let nd = (*needle).as_str();
    let from = from.max(0) as usize;
    if st.len() > CURSOR_MIN_LEN && uses_cursor(s, from.min(st.len())) {
        return cursor_index_of(s, nd, from as u32);
    }
    let from_byte = cp_to_byte(s, st, from);
    match find_bytes(&st[from_byte..], nd) {
        Some(i) => byte_to_cp(s, st, from_byte + i),
        None => -1,
    }
}

/// Codepoint index of last occurrence of `needle` whose start is at or before codepoint index
/// `before`. -1 if none.
#[no_mangle]
pub unsafe extern "C" fn lin_string_last_index_of_from(s: *const LinString, needle: *const LinString, before: i32) -> i32 {
    let st = (*s).as_str();
    let nd = (*needle).as_str();
    if before < 0 { return -1; }
    if st.len() > CURSOR_MIN_LEN && uses_cursor(s, (before as usize).min(st.len())) {
        return cursor_last_index_of(s, nd, before as u32);
    }
    match rfind_from(st, nd, cp_to_byte(s, st, before as usize)) {
        Some(byte_pos) => byte_to_cp(s, st, byte_pos),
        None => -1,
    }
}

/// The byte offset of the last occurrence of `needle` in `st` that starts at or before byte `from`.
#[inline]
fn rfind_from(st: &str, needle: &str, from: usize) -> Option<usize> {
    // A match may start at <= from, so search the prefix ending at from + needle.len().
    let mut end = from.saturating_add(needle.len()).min(st.len());
    while !st.is_char_boundary(end) { end -= 1; }
    rfind_bytes(&st[..end], needle)
}

/// `lin_string_index_of_from` for a string with a cursor: a search loop costs the distance it moves.
#[inline(never)]
unsafe fn cursor_index_of(s: *const LinString, needle: &str, from: u32) -> i32 {
    with_cursor(s, |bytes, cursor| {
        let from_byte = cursor.seek(bytes, from);
        // A cursor's offset is on a character boundary of these bytes.
        let st = std::str::from_utf8_unchecked(bytes);
        match find_bytes(&st[from_byte..], needle) {
            Some(i) => cursor.index_of_byte(bytes, from_byte + i) as i32,
            None => -1,
        }
    })
}

/// `lin_string_last_index_of_from` for a string with a cursor.
#[inline(never)]
unsafe fn cursor_last_index_of(s: *const LinString, needle: &str, before: u32) -> i32 {
    with_cursor(s, |bytes, cursor| {
        let before_byte = cursor.seek(bytes, before);
        let st = std::str::from_utf8_unchecked(bytes);
        match rfind_from(st, needle, before_byte) {
            Some(at) => cursor.index_of_byte(bytes, at) as i32,
            None => -1,
        }
    })
}

/// Returns true if the string is empty or contains only whitespace. No allocation.
#[no_mangle]
pub unsafe extern "C" fn lin_string_is_blank(s: *const LinString) -> bool {
    (*s).as_str().chars().all(|c| c.is_whitespace())
}

/// The number of characters `lin_string_trim_start` would remove.
#[no_mangle]
pub unsafe extern "C" fn lin_string_leading_blank(s: *const LinString) -> i32 {
    (*s).as_str().chars().take_while(|c| c.is_whitespace()).count() as i32
}

#[no_mangle]
pub unsafe extern "C" fn lin_string_contains(s: *const LinString, needle: *const LinString) -> bool {
    let st = (*s).as_str();
    let nd = (*needle).as_str();
    find_bytes(st, nd).is_some()
}

#[no_mangle]
pub unsafe extern "C" fn lin_string_starts_with(s: *const LinString, prefix: *const LinString) -> bool {
    let st = (*s).as_str();
    let pf = (*prefix).as_str();
    st.starts_with(pf)
}

#[no_mangle]
pub unsafe extern "C" fn lin_string_ends_with(s: *const LinString, suffix: *const LinString) -> bool {
    let st = (*s).as_str();
    let sf = (*suffix).as_str();
    st.ends_with(sf)
}

#[no_mangle]
pub unsafe extern "C-unwind" fn lin_string_replace(s: *const LinString, pattern: *const LinString, replacement: *const LinString) -> *mut LinString {
    let pat = (*pattern).as_str();
    let rep = (*replacement).as_str();
    if pat.is_empty() {
        return owned_change(s, &(*s).as_str().replace(pat, rep));
    }
    replace_matches(s, pat, rep)
}

/// `std/string.replace`: `s` with the first occurrence of `pattern` replaced, `s` itself when there is
/// none.
#[no_mangle]
pub unsafe extern "C-unwind" fn lin_string_replace_first(
    s: *const LinString,
    pattern: *const LinString,
    replacement: *const LinString,
) -> *mut LinString {
    let (st, pat, rep) = ((*s).as_str(), (*pattern).as_str(), (*replacement).as_str());
    let Some(at) = find_bytes(st, pat) else {
        return share_string(s);
    };
    let after = at + pat.len();
    let total = (st.len() - pat.len()).saturating_add(rep.len());
    checked_len(total);
    let out = string_alloc_uninit(total);
    let to = (*out).data.as_mut_ptr();
    std::ptr::copy_nonoverlapping(st.as_ptr(), to, at);
    std::ptr::copy_nonoverlapping(rep.as_ptr(), to.add(at), rep.len());
    std::ptr::copy_nonoverlapping(st.as_ptr().add(after), to.add(at + rep.len()), st.len() - after);
    out
}

#[no_mangle]
pub unsafe extern "C-unwind" fn lin_string_repeat(s: *const LinString, count: i32) -> *mut LinString {
    let st = (*s).as_str();
    let total = st.len().saturating_mul(count.max(0) as usize);
    checked_len(total);
    let out = string_alloc_uninit(total);
    if total > 0 {
        let to = (*out).data.as_mut_ptr();
        std::ptr::copy_nonoverlapping(st.as_ptr(), to, st.len());
        // Each copy doubles what is written.
        let mut written = st.len();
        while written < total {
            let more = written.min(total - written);
            std::ptr::copy_nonoverlapping(to, to.add(written), more);
            written += more;
        }
    }
    out
}

/// `s` with `needed` code points of the repeated `pad` before it, or after it when `at_end`.
unsafe fn string_pad(s: *const LinString, pad: *const LinString, needed: i32, at_end: bool) -> *mut LinString {
    let text = (*s).as_str().as_bytes();
    let pad = (*pad).as_str();
    let needed = needed.max(0) as usize;
    // A one-byte pad, the usual one, needs no code point counting and fills without a copy per character.
    let byte = match *pad.as_bytes() {
        [byte] => Some(byte),
        _ => None,
    };
    let fill = if byte.is_some() {
        needed
    } else {
        let pad_chars = count_codepoints(pad.as_bytes()).max(1);
        let partial_bytes = byte_of_char(pad.as_bytes(), needed % pad_chars);
        (needed / pad_chars) * pad.len() + partial_bytes
    };
    let total = fill + text.len();
    let out = string_alloc_uninit(total);
    let buf = std::slice::from_raw_parts_mut((*out).data.as_mut_ptr(), total);
    let (fill_at, text_at) = if at_end { (text.len(), 0) } else { (0, fill) };
    buf[text_at..text_at + text.len()].copy_from_slice(text);
    let filled = &mut buf[fill_at..fill_at + fill];
    match byte {
        Some(byte) => filled.fill(byte),
        None => {
            for chunk in filled.chunks_mut(pad.len().max(1)) {
                chunk.copy_from_slice(&pad.as_bytes()[..chunk.len()]);
            }
        }
    }
    out
}

#[no_mangle]
pub unsafe extern "C-unwind" fn lin_string_pad_start(s: *const LinString, pad: *const LinString, needed: i32) -> *mut LinString {
    string_pad(s, pad, needed, false)
}

#[no_mangle]
pub unsafe extern "C-unwind" fn lin_string_pad_end(s: *const LinString, pad: *const LinString, needed: i32) -> *mut LinString {
    string_pad(s, pad, needed, true)
}

/// Call `part` with each part of `split(st, delim)` in order, until it returns false.
#[inline(always)]
fn split_parts<'a>(st: &'a str, delim: &str, mut part: impl FnMut(&'a str) -> bool) {
    if delim.is_empty() {
        // Each whole UTF-8 sequence, never a broken byte; `"".split("")` is `[]`, where Rust's
        // `str::split("")` also matches at both ends.
        for (i, c) in st.char_indices() {
            if !part(&st[i..i + c.len_utf8()]) {
                return;
            }
        }
    } else if let [byte] = delim.as_bytes() {
        let mut from = 0;
        for at in memchr::memchr_iter(*byte, st.as_bytes()) {
            if !part(&st[from..at]) {
                return;
            }
            from = at + 1;
        }
        part(&st[from..]);
    } else {
        split_on_text(st, delim, part);
    }
}

/// [`split_parts`] for a delimiter of two bytes or more, out of line so that it takes no registers
/// from the one-byte loop.
#[inline(never)]
fn split_on_text<'a>(st: &'a str, delim: &str, mut part: impl FnMut(&'a str) -> bool) {
    let mut from = 0;
    let mut stopped = false;
    each_match(st, delim, |at| {
        stopped = !part(&st[from..at]);
        from = at + delim.len();
        !stopped
    });
    if !stopped {
        part(&st[from..]);
    }
}

/// Part `index` of `split(s, delimiter)`, which the caller has checked is in range.
pub(crate) unsafe fn split_field<'a>(s: *const LinString, delimiter: *const LinString, index: i64) -> &'a str {
    let mut left = index;
    let mut found = "";
    split_parts((*s).as_str(), (*delimiter).as_str(), |p| {
        if left == 0 {
            found = p;
        }
        left -= 1;
        left >= 0
    });
    found
}

/// `length(split(s, delimiter))`.
#[no_mangle]
pub unsafe extern "C" fn lin_string_field_count(s: *const LinString, delimiter: *const LinString) -> i64 {
    let (st, delim) = ((*s).as_str(), (*delimiter).as_str());
    match delim.as_bytes() {
        [byte] => memchr::memchr_iter(*byte, st.as_bytes()).count() as i64 + 1,
        _ => {
            let mut n = 0;
            split_parts(st, delim, |_| {
                n += 1;
                true
            });
            n
        }
    }
}

/// `split(s, delimiter)[index]` without the list, for an index in range.
#[no_mangle]
pub unsafe extern "C" fn lin_string_field(s: *const LinString, delimiter: *const LinString, index: i64) -> *mut LinString {
    let part = split_field(s, delimiter, index);
    lin_string_from_bytes(part.as_ptr(), part.len())
}

/// `split(st, "")`, whose length is known before the first part, so the list is filled where it is.
#[inline(never)]
unsafe fn split_chars(st: &str) -> *mut crate::array::LinArray {
    if st.is_ascii() {
        let chars = &ASCII_STR_CACHE.get_or_init(|| immortal_scope(build_ascii_str_cache)).0;
        let mut bytes = st.bytes();
        return crate::array::string_list(st.len(), || chars[(bytes.next().unwrap_unchecked() & 0x7f) as usize]);
    }
    let mut rest = st.char_indices();
    crate::array::string_list(count_codepoints(st.as_bytes()), || {
        let (i, c) = rest.next().unwrap_unchecked();
        text_string(&st.as_bytes()[i..i + c.len_utf8()])
    })
}

#[no_mangle]
pub unsafe extern "C-unwind" fn lin_string_split(s: *const LinString, delimiter: *const LinString) -> *mut crate::array::LinArray {
    use crate::array::{lin_array_alloc, lin_array_push};
    use crate::tagged::TAG_STR;
    let st = (*s).as_str();
    let delim = (*delimiter).as_str();
    if delim.is_empty() {
        return split_chars(st);
    }
    let arr = lin_array_alloc(4);
    let push_part = |part: &str| {
        let part_str = text_string(part.as_bytes());
        let cell = &part_str as *const *mut LinString as *const u8;
        // Tag each element TAG_STR (not 0/TAG_NULL): the array owns the fresh string.
        // A wrong tag makes generic iteration (for/map) read the element as null and
        // leaks the string on array release.
        lin_array_push(arr, cell, TAG_STR);
    };
    split_parts(st, delim, |part| {
        push_part(part);
        true
    });
    arr
}

#[no_mangle]
pub unsafe extern "C-unwind" fn lin_string_join(arr: *const crate::array::LinArray, separator: *const LinString) -> *mut LinString {
    use crate::array::{lin_array_length, lin_array_get};
    let n = lin_array_length(arr) as usize;
    let sep = (*separator).as_str();
    let mut parts: Vec<&str> = Vec::with_capacity(n);
    for i in 0..n {
        let elem = lin_array_get(arr, i as i64);
        // Element payload is a LinString*
        let payload_ptr = (elem as *const u8).add(8) as *const *mut LinString;
        let s_ptr = *payload_ptr;
        parts.push((*s_ptr).as_str());
    }
    let result = parts.join(sep);
    lin_string_from_bytes(result.as_ptr(), result.len())
}

/// Walk a named descriptor (STANDALONE struct, struct-relative offsets) and push each field as
/// `"name": value` (display format) into `out`. No intermediate LinMap is built.
/// `sealed` must be the struct base pointer (WITH header); descriptor offsets are struct-relative.
#[inline(always)]
unsafe fn push_display_sealed_struct(out: &mut String, sealed: *const u8, named_desc: *const u8) {
    push_display_record(out, sealed, named_desc, crate::deep::record_nests(sealed))
}

#[inline(always)]
unsafe fn push_display_record(out: &mut String, sealed: *const u8, named_desc: *const u8, nests: bool) {
    crate::deep::walk_into_if(nests, sealed as usize, crate::deep::PRINT, || {
        if named_desc.is_null() { out.push_str("{}"); return; }
        out.push('{');
        let mut first = true;
        crate::sealed::record_walk_fields(named_desc, |name_bytes, offset, nkind, nested| {
            if !first { out.push_str(", "); }
            first = false;
            // Key (unescaped display format, matches push_display_map)
            out.push('"');
            out.push_str(std::str::from_utf8_unchecked(name_bytes));
            out.push_str("\": ");
            // Box the field value, recurse push_display_value, then release the box.
            let boxed = crate::sealed::box_field_value(sealed, offset, nkind, nested);
            if boxed.is_null() {
                out.push_str("null");
            } else {
                push_display_value(out, boxed as *const TaggedVal);
                crate::tagged::lin_tagged_release(boxed);
            }
        });
        out.push('}');
    })
}

/// Walk a named descriptor (PAYLOAD-relative, header-less element) and push display format.
/// `payload` is header-less (a sealed-record array element); offsets are struct-relative so we
/// add SEALED_HEADER to the slot address (i.e. treat payload as if it were `sealed + SEALED_HEADER`,
/// so `sealed = payload - SEALED_HEADER`). Descriptor offsets include the header, so the slot is
/// `(payload - SEALED_HEADER) + offset = payload + (offset - SEALED_HEADER)`.
unsafe fn push_display_sealed_payload(out: &mut String, payload: *const u8, named_desc: *const u8, nests: bool) {
    use crate::sealed::SEALED_HEADER;
    // Treat as a struct starting SEALED_HEADER bytes before the payload.
    let pseudo_sealed = payload.sub(SEALED_HEADER);
    push_display_record(out, pseudo_sealed, named_desc, nests);
}

/// Same as push_display_sealed_struct but emits strict JSON (keys+strings escaped, no trailing space).
#[inline(always)]
unsafe fn push_json_sealed_struct(out: &mut String, sealed: *const u8, named_desc: *const u8) {
    push_json_record(out, sealed, named_desc, crate::deep::record_nests(sealed))
}

#[inline(always)]
unsafe fn push_json_record(out: &mut String, sealed: *const u8, named_desc: *const u8, nests: bool) {
    crate::deep::walk_into_if(nests, sealed as usize, crate::deep::JSON, || {
        if named_desc.is_null() { out.push_str("{}"); return; }
        out.push('{');
        let mut first = true;
        crate::sealed::record_walk_fields(named_desc, |name_bytes, offset, nkind, nested| {
            let name = std::str::from_utf8_unchecked(name_bytes);
            if crate::sealed::field_name_is_plain(name_bytes) {
                push_json_plain_key(out, name, first);
            } else {
                if !first { out.push(','); }
                push_json_escaped(out, name);
                out.push(':');
            }
            first = false;
            push_json_field(out, sealed, offset, nkind, nested);
        });
        out.push('}');
    })
}

/// `"name":`, after a comma unless it is the `first` field, for a name that needs no escape. A short
/// name is copied by fixed-size loads and stores, as `memcpy` costs more than the copy.
#[inline]
fn push_json_plain_key(out: &mut String, name: &str, first: bool) {
    let len = name.len();
    out.reserve(len + 4);
    // SAFETY: `len + 4` bytes are reserved, every store is within them, and the length is advanced over
    // what was stored: ASCII punctuation around a whole `str`.
    unsafe {
        let buf = out.as_mut_vec();
        let mut at = buf.as_mut_ptr().add(buf.len());
        if !first {
            *at = b',';
            at = at.add(1);
        }
        *at = b'"';
        let (src, dst) = (name.as_ptr(), at.add(1));
        if len > SHORT_STRING {
            std::ptr::copy_nonoverlapping(src, dst, len);
        } else if len >= 8 {
            dst.cast::<u64>().write_unaligned(src.cast::<u64>().read_unaligned());
            dst.add(len - 8).cast::<u64>().write_unaligned(src.add(len - 8).cast::<u64>().read_unaligned());
        } else if len >= 4 {
            dst.cast::<u32>().write_unaligned(src.cast::<u32>().read_unaligned());
            dst.add(len - 4).cast::<u32>().write_unaligned(src.add(len - 4).cast::<u32>().read_unaligned());
        } else if len > 0 {
            *dst = *src;
            *dst.add(len / 2) = *src.add(len / 2);
            *dst.add(len - 1) = *src.add(len - 1);
        }
        *dst.add(len) = b'"';
        *dst.add(len + 1) = b':';
        buf.set_len(buf.len() + len + 4 - usize::from(first));
    }
}

/// One record field as strict JSON. Scalars and strings are read from the slot; the rest are
/// boxed for [`push_json_value`].
unsafe fn push_json_field(out: &mut String, sealed: *const u8, offset: u32, nkind: u32, nested: *const u8) {
    use crate::sealed::NKind;
    let slot = sealed.add(offset as usize);
    match NKind::from_u32(nkind) {
        Some(NKind::Int32) => push_json_int(out, *(slot as *const i32)),
        Some(NKind::Int16) => push_json_int(out, *(slot as *const i16)),
        Some(NKind::Int8) => push_json_int(out, *(slot as *const i8)),
        Some(NKind::Int64) => push_json_int(out, *(slot as *const i64)),
        Some(NKind::UInt32) => push_json_int(out, *(slot as *const u32)),
        Some(NKind::UInt16) => push_json_int(out, *(slot as *const u16)),
        Some(NKind::UInt8) => push_json_int(out, *slot),
        Some(NKind::UInt64) => push_json_int(out, *(slot as *const u64)),
        Some(NKind::Float64) => push_json_float(out, *(slot as *const f64)),
        Some(NKind::Float32) => push_json_float(out, f32_display_f64(*(slot as *const f32))),
        Some(NKind::Bool) => out.push_str(if *slot != 0 { "true" } else { "false" }),
        Some(NKind::Str) => match (*(slot as *const *const LinString)).as_ref() {
            Some(s) => push_json_escaped(out, s.as_str()),
            None => out.push_str("null"),
        },
        Some(NKind::Tagged) => push_json_value(out, slot as *const TaggedVal),
        // A list, map or record is written from the slot, with no box around it.
        Some(kind @ (NKind::Array | NKind::Map | NKind::Sealed)) => {
            let child = *(slot as *const *const u8);
            match kind {
                _ if child.is_null() => out.push_str("null"),
                NKind::Array => push_json_array(out, child as *const crate::array::LinArray),
                NKind::Map => push_json_map(out, child as *const crate::map::LinMap),
                _ => push_json_sealed_struct(out, child, *(child.add(16) as *const *const u8)),
            }
        }
        _ => {
            let boxed = crate::sealed::box_field_value(sealed, offset, nkind, nested);
            if boxed.is_null() {
                out.push_str("null");
            } else {
                push_json_value(out, boxed as *const TaggedVal);
                crate::tagged::lin_tagged_release(boxed);
            }
        }
    }
}

/// Same as push_display_sealed_payload but emits strict JSON.
unsafe fn push_json_sealed_payload(out: &mut String, payload: *const u8, named_desc: *const u8, nests: bool) {
    use crate::sealed::SEALED_HEADER;
    let pseudo_sealed = payload.sub(SEALED_HEADER);
    push_json_record(out, pseudo_sealed, named_desc, nests);
}

/// Recursively convert a TaggedVal to its (lossy, display) JSON string representation.
/// Used for toString(obj), toString(arr), and string interpolation of complex values.
///
/// This is the DISPLAY stringifier: unlike the strict-JSON `push_json_value`, string values
/// and object keys are emitted UNESCAPED, container separators are `", "` (comma-space), and
/// object entries are `"key": value`. The push_display_* helpers below append into one reused
/// String to avoid the former `Vec<String>`+`format!`-per-element+`join` (N+1 allocs).
pub unsafe fn tagged_to_json_string(tagged: *const TaggedVal) -> String {
    let mut out = String::new();
    push_display_value(&mut out, tagged);
    out
}

/// Display float formatting for a scalar (TAG_FLOAT32/64) box. Same rule as the flat-array
/// path (`push_display_float_dot1`): whole floats keep `.0` everywhere (issue #111).
/// A Float32 must be passed through `f32_display_f64` first so it shows at f32 precision.
fn push_display_float_plain(out: &mut String, f: f64) {
    push_display_float_dot1(out, f);
}

/// Display float formatting for a flat scalar-array element: integral magnitudes < 1e15 render
/// with a trailing `.1` decimal; everything else plain `{}`.
fn push_display_float_dot1(out: &mut String, f: f64) {
    fmt_f64_into(out, f);
}

unsafe fn push_display_value(out: &mut String, tagged: *const TaggedVal) {
    use std::fmt::Write as _;
    if tagged.is_null() {
        out.push_str("null");
        return;
    }
    let tag = (*tagged).tag;
    let payload = (*tagged).payload;
    if tag == TAG_NULL { out.push_str("null"); return; }
    if tag == TAG_BOOL { out.push_str(if payload != 0 { "true" } else { "false" }); return; }
    if tag == TAG_INT32 { let _ = write!(out, "{}", payload as i32); return; }
    if tag == TAG_INT64 { let _ = write!(out, "{}", payload as i64); return; }
    if tag == crate::tagged::TAG_UINT64 { let _ = write!(out, "{}", payload); return; }
    if tag == TAG_FLOAT32 {
        push_display_float_plain(out, f32_display_f64(f32::from_bits(payload as u32)));
        return;
    }
    if tag == TAG_FLOAT64 {
        push_display_float_plain(out, f64::from_bits(payload));
        return;
    }
    if tag == TAG_STR {
        let s = payload as *const LinString;
        if s.is_null() { out.push_str("null"); return; }
        out.push('"');
        out.push_str((*s).as_str());
        out.push('"');
        return;
    }
    if tag == TAG_ARRAY {
        let arr = payload as *const crate::array::LinArray;
        if arr.is_null() { out.push_str("[]"); return; }
        push_display_array(out, arr);
        return;
    }
    if tag == TAG_MAP {
        let map = payload as *const crate::map::LinMap;
        if map.is_null() { out.push_str("{}"); return; }
        push_display_map(out, map);
        return;
    }
    if tag == crate::tagged::TAG_SUMNODE {
        // KEEP-PACKED-THROUGH-RECORD-FIELDS boundary: a kept-packed `*SumNode` field reached the
        // (lossy display) stringifier — materialize to a real LinMap (Phase 2: open objects are
        // LinMap-backed) and serialize, then release the transient.
        crate::deep::walk_into(payload as usize, crate::deep::PRINT, || {
            let map = crate::sumnode::lin_sumnode_materialize(payload as *mut u8);
            if map.is_null() {
                out.push_str("[object]");
                return;
            }
            push_display_map(out, map as *const crate::map::LinMap);
            crate::map::lin_map_release(map as *mut crate::map::LinMap);
        });
        return;
    }
    if tag == crate::tagged::TAG_RECORD {
        let sealed = payload as *const u8;
        let named_desc = if sealed.is_null() { std::ptr::null() } else {
            *((sealed.add(16)) as *const *const u8)
        };
        push_display_sealed_struct(out, sealed, named_desc);
        return;
    }
    out.push_str("[object]");
}

unsafe fn array_to_json_string(arr: *const crate::array::LinArray) -> String {
    let mut out = String::new();
    push_display_array(&mut out, arr);
    out
}

unsafe fn push_display_array(out: &mut String, arr: *const crate::array::LinArray) {
    crate::deep::walk_into_if(crate::deep::array_nests(arr), arr as usize, crate::deep::PRINT, || {
        use crate::tagged::*;
        use crate::array::{SEALED_ARRAY_TAG, SEALED_PTR_ARRAY_TAG};
        use std::fmt::Write as _;
        let len = (*arr).len as usize;
        let elem_tag = (*arr).elem_tag;
        out.push('[');
        for i in 0..len {
            if i > 0 {
                out.push_str(", ");
            }
            match elem_tag {
                0xFF => {
                    // Tagged array: elements are TaggedVal structs (16 bytes each).
                    let elem = (*arr).data.add(i);
                    push_display_value(out, elem as *const TaggedVal);
                }
                TAG_INT32 => { let _ = write!(out, "{}", *((*arr).data as *const i32).add(i)); }
                TAG_INT64 => { let _ = write!(out, "{}", *((*arr).data as *const i64).add(i)); }
                TAG_FLOAT32 => push_display_float_dot1(out, f32_display_f64(*((*arr).data as *const f32).add(i))),
                TAG_FLOAT64 => push_display_float_dot1(out, *((*arr).data as *const f64).add(i)),
                TAG_BOOL => out.push_str(if *((*arr).data as *const u8).add(i) != 0 { "true" } else { "false" }),
                TAG_UINT8 => { let _ = write!(out, "{}", *((*arr).data as *const u8).add(i)); }
                TAG_INT8 => { let _ = write!(out, "{}", *((*arr).data as *const i8).add(i)); }
                TAG_UINT16 => { let _ = write!(out, "{}", *((*arr).data as *const u16).add(i)); }
                TAG_INT16 => { let _ = write!(out, "{}", *((*arr).data as *const i16).add(i)); }
                TAG_UINT32 => { let _ = write!(out, "{}", *((*arr).data as *const u32).add(i)); }
                TAG_UINT64 => { let _ = write!(out, "{}", *((*arr).data as *const u64).add(i)); }
                SEALED_ARRAY_TAG => {
                    // 0xFE inline packed element: walk descriptor directly, no intermediate LinMap.
                    let payload = ((*arr).data as *const u8).add(i * (*arr).elem_stride as usize);
                    push_display_sealed_payload(out, payload, (*arr).elem_named_desc, !crate::array::elements_are_flat_records(arr));
                }
                SEALED_PTR_ARRAY_TAG => {
                    // 0xFD pointer-backed element: walk struct descriptor directly.
                    let sptr = *(((*arr).data as *const *mut u8).add(i));
                    if sptr.is_null() { out.push_str("null"); } else {
                        let named_desc = *((sptr.add(16)) as *const *const u8);
                        push_display_sealed_struct(out, sptr as *const u8, named_desc);
                    }
                }
                _ => out.push_str("null"),
            }
        }
        out.push(']');
    })
}

/// Serialize a LinMap (string-keyed open object) to JSON.
unsafe fn push_display_map(out: &mut String, map: *const crate::map::LinMap) {
    crate::deep::walk_into_if(crate::deep::map_nests(map), map as usize, crate::deep::PRINT, || {
        if map.is_null() { out.push_str("{}"); return; }
        // Iterate the map's INSERTION-ORDER array so a record (which is now map-backed) serialises in
        // field-declaration order, matching the legacy LinObject behaviour. (Was: collect slots + sort
        // alphabetically — a Phase-3 key-order regression for records.)
        let len = (*map).len as usize;
        let is_int = crate::map::map_is_int_keyed(map);
        out.push('{');
        if !(*map).order.is_null() {
            for i in 0..len {
                if i > 0 { out.push_str(", "); }
                out.push('"');
                let raw = crate::map::order_key(map, i);
                let value = if is_int {
                    out.push_str(&crate::map::fmt_int_map_key(map, raw));
                    crate::map::map_value_int(map, raw as i64)
                } else {
                    let key_ptr = raw as *const crate::string::LinString;
                    if !key_ptr.is_null() { out.push_str((*key_ptr).as_str()); }
                    crate::map::map_value(map, key_ptr)
                };
                out.push_str("\": ");
                push_display_value(out, value.as_ref().map_or(std::ptr::null(), |value| value));
            }
        }
        out.push('}');
    })
}

/// Convert a LinArray* to its JSON string representation.
#[no_mangle]
pub unsafe extern "C-unwind" fn lin_array_to_string(arr: *const crate::array::LinArray) -> *mut LinString {
    if arr.is_null() {
        return lin_string_from_bytes(b"null".as_ptr(), 4);
    }
    let s = array_to_json_string(arr);
    string_of(s.as_bytes())
}

/// Convert a LinMap* (open object / TAG_MAP) to its JSON string representation.
#[no_mangle]
pub unsafe extern "C-unwind" fn lin_map_to_string(map: *const crate::map::LinMap) -> *mut LinString {
    if map.is_null() {
        return lin_string_from_bytes(b"null".as_ptr(), 4);
    }
    let mut out = String::new();
    push_display_map(&mut out, map);
    string_of(out.as_bytes())
}

/// Produce a canonical, type-tagged key string for any value, suitable for use as an object key.
/// This allows using a plain {} object as a hash set keyed on arbitrary Lin values.
///
/// Format (type-prefixed to avoid cross-type collisions):
///   null      → "N"
///   bool      → "b:true" / "b:false"
///   int32     → "i:<n>"
///   int64     → "I:<n>"
///   float32   → "f:<n>"
///   float64   → "F:<n>"
///   string    → "s:<content>"
///   array     → "a:[<elem>,...]"  (elements recursively keyed)
///   object    → "o:{<k1>:<v1>,...}" (keys sorted for order-independence)
///   function  → "fn:<pointer>"  (identity — consistent with no function equality)
///   iterator  → "it:<pointer>"
#[no_mangle]
pub unsafe extern "C-unwind" fn lin_value_key(tagged: *const TaggedVal) -> *mut LinString {
    let s = tagged_to_key_string(tagged);
    string_of(s.as_bytes())
}

unsafe fn tagged_to_key_string(tagged: *const TaggedVal) -> String {
    use crate::tagged::*;
    if tagged.is_null() {
        return "N".to_string();
    }
    let tag = (*tagged).tag;
    let payload = (*tagged).payload;
    match tag {
        TAG_NULL => "N".to_string(),
        TAG_BOOL => format!("b:{}", if payload != 0 { "true" } else { "false" }),
        TAG_INT32 => format!("i:{}", payload as i32),
        TAG_INT64 => format!("I:{}", payload as i64),
        TAG_UINT64 => format!("U:{}", payload),
        // Width-independent: an exact Float32 widens losslessly, so equal values share a key.
        TAG_FLOAT32 => format!("F:{}", f32::from_bits(payload as u32) as f64),
        TAG_FLOAT64 => format!("F:{}", f64::from_bits(payload)),
        TAG_STR => {
            let s = payload as *const LinString;
            if s.is_null() { return "s:".to_string(); }
            format!("s:{}", (*s).as_str())
        }
        TAG_ARRAY | TAG_MAP | TAG_RECORD | TAG_SUMNODE => {
            let nests = crate::deep::nests(tag, payload as usize);
            crate::deep::walk_into_if(nests, payload as usize, crate::deep::HASH, || container_key_string(tag, payload))
        }
        crate::tagged::TAG_FUNCTION => format!("fn:{:#x}", payload),
        _ => format!("?:{}", payload),
    }
}

/// [`tagged_to_key_string`] of a list, map, record or sum node.
unsafe fn container_key_string(tag: u8, payload: u64) -> String {
    use crate::tagged::*;
    match tag {
        TAG_ARRAY => {
            let arr = payload as *const crate::array::LinArray;
            if arr.is_null() { return "a:[]".to_string(); }
            let len = (*arr).len as usize;
            let elem_tag = (*arr).elem_tag;
            let mut parts = Vec::with_capacity(len);
            for i in 0..len {
                // Flat (unboxed) scalar arrays store raw values, not TaggedVal structs,
                // so decode per elem_tag exactly like array_to_json_string does. A tagged
                // array (elem_tag == 0xFF) recurses element-by-element.
                let part = match elem_tag {
                    0xFF => {
                        let elem = (*arr).data.add(i) as *const TaggedVal;
                        tagged_to_key_string(elem)
                    }
                    TAG_INT32 => format!("i:{}", *((*arr).data as *const i32).add(i)),
                    TAG_INT64 => format!("I:{}", *((*arr).data as *const i64).add(i)),
                    TAG_FLOAT32 => format!("F:{}", *((*arr).data as *const f32).add(i) as f64),
                    TAG_FLOAT64 => format!("F:{}", *((*arr).data as *const f64).add(i)),
                    TAG_BOOL => format!("b:{}", if *((*arr).data as *const u8).add(i) != 0 { "true" } else { "false" }),
                    TAG_UINT8 => format!("i:{}", *((*arr).data as *const u8).add(i)),
                    TAG_INT8 => format!("i:{}", *((*arr).data as *const i8).add(i)),
                    TAG_UINT16 => format!("i:{}", *((*arr).data as *const u16).add(i)),
                    TAG_INT16 => format!("i:{}", *((*arr).data as *const i16).add(i)),
                    // u32 zero-extends to a positive Int64 (matches flat→tagged boxing).
                    TAG_UINT32 => format!("I:{}", *((*arr).data as *const u32).add(i) as u64),
                    TAG_UINT64 => format!("U:{}", *((*arr).data as *const u64).add(i)),
                    crate::array::SEALED_ARRAY_TAG => {
                        // 0xFE inline sealed-record: walk descriptor directly for key-stringify.
                        let payload = ((*arr).data as *const u8).add(i * (*arr).elem_stride as usize);
                        // Field offsets include the struct header, which an inline element lacks.
                        record_key_string(payload.sub(crate::sealed::SEALED_HEADER), (*arr).elem_named_desc)
                    }
                    crate::array::SEALED_PTR_ARRAY_TAG => {
                        // 0xFD pointer-backed sealed-record: walk struct descriptor directly.
                        let sptr = *(((*arr).data as *const *mut u8).add(i));
                        if sptr.is_null() { "N".to_string() } else {
                            let named_desc = *((sptr.add(16)) as *const *const u8);
                            record_key_string(sptr as *const u8, named_desc)
                        }
                    }
                    _ => "N".to_string(),
                };
                parts.push(part);
            }
            format!("a:[{}]", parts.join(","))
        }
        TAG_MAP => {
            let map = payload as *const crate::map::LinMap;
            if map.is_null() { return "o:{}".to_string(); }
            let is_int = crate::map::map_is_int_keyed(map);
            let mut pairs: Vec<(String, String)> = Vec::new();
            crate::map::map_for_each_slot(map, |key_bits, val| {
                let key_str = if is_int {
                    crate::map::fmt_int_map_key(map, key_bits)
                } else {
                    let key_ptr = key_bits as *const crate::string::LinString;
                    if key_ptr.is_null() { String::new() } else { (*key_ptr).as_str().to_string() }
                };
                let val_str = tagged_to_key_string(&val as *const TaggedVal);
                pairs.push((key_str, val_str));
            });
            object_key_string(pairs)
        }
        TAG_RECORD => {
            let sptr = payload as *const u8;
            if sptr.is_null() { return "N".to_string(); }
            let named_desc = *((sptr.add(16)) as *const *const u8);
            record_key_string(sptr, named_desc)
        }
        // A keep-packed sum node keys like the map it materialises to.
        TAG_SUMNODE => {
            let m = crate::sumnode::lin_sumnode_materialize(payload as *mut u8) as *mut crate::map::LinMap;
            if m.is_null() { return "N".to_string(); }
            let as_map = TaggedVal { tag: TAG_MAP, _pad: [0; 7], payload: m as u64 };
            let s = tagged_to_key_string(&as_map);
            crate::map::lin_map_release(m);
            s
        }
        _ => unreachable!(),
    }
}

/// The `lin_value_key` of an object from its keyed fields, in any order.
fn object_key_string(mut pairs: Vec<(String, String)>) -> String {
    pairs.sort_by(|a, b| a.0.cmp(&b.0));
    let inner: Vec<String> = pairs.into_iter().map(|(k, v)| format!("{}:{}", k, v)).collect();
    format!("o:{{{}}}", inner.join(","))
}

/// A packed record keys like the map holding the same entries.
unsafe fn record_key_string(sealed: *const u8, named_desc: *const u8) -> String {
    let mut pairs: Vec<(String, String)> = Vec::new();
    if !named_desc.is_null() {
        crate::sealed::record_walk_fields(named_desc, |name_bytes, offset, nkind, nested| {
            let name = String::from_utf8_lossy(name_bytes).into_owned();
            let boxed = crate::sealed::box_field_value(sealed, offset, nkind, nested);
            pairs.push((name, tagged_to_key_string(boxed as *const TaggedVal)));
            if !boxed.is_null() {
                crate::tagged::lin_tagged_release(boxed);
            }
        });
    }
    object_key_string(pairs)
}

/// Copy `len` bytes, a piece of up to [`SHORT_STRING`] of them by two loads that overlap in the
/// middle, so that a short piece costs no call. Nothing outside `src..src + len` is read.
#[inline(always)]
unsafe fn copy_piece(src: *const u8, dst: *mut u8, len: usize) {
    if len > SHORT_STRING {
        std::ptr::copy_nonoverlapping(src, dst, len);
    } else if len >= 8 {
        let (a, b) = (src.cast::<u64>().read_unaligned(), src.add(len - 8).cast::<u64>().read_unaligned());
        dst.cast::<u64>().write_unaligned(a);
        dst.add(len - 8).cast::<u64>().write_unaligned(b);
    } else if len >= 4 {
        let (a, b) = (src.cast::<u32>().read_unaligned(), src.add(len - 4).cast::<u32>().read_unaligned());
        dst.cast::<u32>().write_unaligned(a);
        dst.add(len - 4).cast::<u32>().write_unaligned(b);
    } else if len > 0 {
        let (a, b, c) = (*src, *src.add(len / 2), *src.add(len - 1));
        *dst = a;
        *dst.add(len / 2) = b;
        *dst.add(len - 1) = c;
    }
}

/// Join an array of strings with a separator in a single allocation.
/// `arr` must be a LinArray* of LinString* elements (TAG_STR).
#[no_mangle]
pub unsafe extern "C-unwind" fn lin_string_join_arr(arr: *const crate::array::LinArray, separator: *const LinString) -> *mut LinString {
    use crate::array::lin_array_length;
    let n = lin_array_length(arr) as usize;
    if n == 0 {
        return lin_string_from_bytes(b"".as_ptr(), 0);
    }
    let sep = (*separator).as_str();
    let sep_len = sep.len();

    // A `String[]` holds each element's `LinString*` in the payload; the tag is not read.
    let part = |i: usize| {
        let s = (*(*arr).data.add(i)).payload as *const LinString;
        if s.is_null() { "" } else { (*s).as_str() }
    };
    let total_len: usize = (0..n).map(|i| part(i).len()).sum::<usize>() + sep_len * (n - 1);
    checked_len(total_len);
    let result = string_alloc_uninit(total_len);
    let mut dst = (*result).data.as_mut_ptr();
    for i in 0..n {
        if i > 0 {
            copy_piece(sep.as_ptr(), dst, sep_len);
            dst = dst.add(sep_len);
        }
        let s = part(i);
        copy_piece(s.as_ptr(), dst, s.len());
        dst = dst.add(s.len());
    }
    result
}

/// Replace all occurrences of `pattern` in `s` with `replacement` in a single allocation.
#[no_mangle]
pub unsafe extern "C-unwind" fn lin_string_replace_all(
    s: *const LinString,
    pattern: *const LinString,
    replacement: *const LinString,
) -> *mut LinString {
    let pat = (*pattern).as_str();
    if pat.is_empty() {
        return share_string(s);
    }
    replace_matches(s, pat, (*replacement).as_str())
}

/// Convert a TaggedVal* to a string, dispatching on the runtime tag.
/// `tagged` may be null (treated as Null) or a pointer to a TaggedVal.
///
/// OWNERSHIP: returns an OWNED (+1) string the caller must release. Every numeric/null/bool/
/// array/object branch allocates a fresh +1 string, and codegen's `ToString` lowering registers
/// the result as owned and releases it at scope exit. The `TAG_STR` case must therefore RETAIN the
/// borrowed input string before returning it (rather than handing back a +0 alias), or the
/// caller's release over-decrements and double-frees the underlying buffer — the bug behind the
/// intermittent heap corruption when a fresh heap string (e.g. a `join` result) was stringified on
/// an assertion's fail path (`toString(value)` in std/test).
#[no_mangle]
pub unsafe extern "C-unwind" fn lin_tagged_to_string(tagged: *const TaggedVal) -> *mut LinString {
    if tagged.is_null() {
        return lin_null_to_string();
    }
    let tag = (*tagged).tag;
    let payload = (*tagged).payload;
    if tag == TAG_NULL {
        lin_null_to_string()
    } else if tag == TAG_BOOL {
        lin_bool_to_string(payload != 0)
    } else if tag == TAG_INT32 {
        lin_int_to_string(payload as i32 as i64)
    } else if tag == TAG_INT64 {
        lin_int_to_string(payload as i64)
    } else if tag == crate::tagged::TAG_UINT64 {
        lin_uint_to_string(payload)
    } else if tag == TAG_FLOAT32 {
        let f = f32::from_bits(payload as u32);
        lin_float_to_string(f32_display_f64(f))
    } else if tag == TAG_FLOAT64 {
        let f = f64::from_bits(payload);
        lin_float_to_string(f)
    } else if tag == TAG_STR {
        // Return an OWNED reference: retain the borrowed input so the caller's release is
        // balanced (no-op for immortal literals). See the OWNERSHIP note above.
        let s = payload as *mut LinString;
        lin_string_inc_ref(s);
        s
    } else if tag == TAG_ARRAY {
        let arr = payload as *const crate::array::LinArray;
        lin_array_to_string(arr)
    } else if tag == TAG_MAP {
        let map = payload as *const crate::map::LinMap;
        lin_map_to_string(map)
    } else if tag == crate::tagged::TAG_SUMNODE {
        // KEEP-PACKED-THROUGH-RECORD-FIELDS boundary: a kept-packed `*SumNode` that escaped a record
        // field into the type-erased dynamic domain. Materialize to a LinMap (Phase 2: open objects
        // are LinMap-backed), stringify, and release the transient.
        let map = crate::sumnode::lin_sumnode_materialize(payload as *mut u8);
        if map.is_null() {
            return lin_string_from_bytes(b"[object]".as_ptr(), 8);
        }
        let s = lin_map_to_string(map as *const crate::map::LinMap);
        crate::map::lin_map_release(map as *mut crate::map::LinMap);
        s
    } else if tag == crate::tagged::TAG_RECORD {
        let sealed = payload as *const u8;
        let named_desc = if sealed.is_null() { std::ptr::null() } else {
            *((sealed.add(16)) as *const *const u8)
        };
        let mut out = String::new();
        push_display_sealed_struct(&mut out, sealed, named_desc);
        string_of(out.as_bytes())
    } else if tag == crate::tagged::TAG_BIGNUM {
        // Opaque BigInt handle: render its exact base-10 form (so accidental interpolation shows
        // the value rather than `[object]`; the canonical entry point is still std/bignum.toString).
        crate::bignum::bignum_render(payload as *const u8)
    } else if tag == crate::tagged::TAG_DECIMAL {
        // Opaque Decimal handle: render its exact, scale-preserving base-10 form.
        crate::decimal::decimal_render(payload as *const u8)
    } else {
        lin_string_from_bytes(b"[object]".as_ptr(), 8)
    }
}

/// Recursively serialize a TaggedVal to STRICT, valid JSON, appending to `out`.
///
/// Differs from `tagged_to_json_string` (the lossy display stringifier above) in two ways
/// required for valid JSON: string VALUES and object KEYS are escaped via the same
/// `push_json_escaped` helper that backs `lin_json_escape`, and non-finite floats
/// (NaN/±Inf, which are not representable in JSON) are emitted as `null` — matching
/// JavaScript's `JSON.stringify`. This is a READ-ONLY walk: it borrows the value and never
/// retains/releases or frees anything.
unsafe fn push_json_value(out: &mut String, tagged: *const TaggedVal) {
    use crate::tagged::*;
    if tagged.is_null() {
        out.push_str("null");
        return;
    }
    let tag = (*tagged).tag;
    let payload = (*tagged).payload;
    match tag {
        TAG_NULL => out.push_str("null"),
        TAG_BOOL => out.push_str(if payload != 0 { "true" } else { "false" }),
        TAG_INT32 => push_json_int(out, payload as i32),
        TAG_INT64 => push_json_int(out, payload as i64),
        TAG_UINT64 => push_json_int(out, payload),
        TAG_FLOAT32 => push_json_float(out, f32_display_f64(f32::from_bits(payload as u32))),
        TAG_FLOAT64 => push_json_float(out, f64::from_bits(payload)),
        TAG_STR => {
            let s = payload as *const LinString;
            if s.is_null() {
                out.push_str("null");
            } else {
                push_json_escaped(out, (*s).as_str());
            }
        }
        TAG_ARRAY => {
            let arr = payload as *const crate::array::LinArray;
            push_json_array(out, arr);
        }
        TAG_MAP => {
            let map = payload as *const crate::map::LinMap;
            push_json_map(out, map);
        }
        crate::tagged::TAG_SUMNODE => {
            // KEEP-PACKED-THROUGH-RECORD-FIELDS boundary: materialize the kept-packed `*SumNode` to a
            // LinMap (Phase 2: open objects are LinMap-backed), serialize, release the transient.
            crate::deep::walk_into(payload as usize, crate::deep::JSON, || {
                let map = crate::sumnode::lin_sumnode_materialize(payload as *mut u8);
                if map.is_null() {
                    out.push_str("null");
                } else {
                    push_json_map(out, map as *const crate::map::LinMap);
                    crate::map::lin_map_release(map as *mut crate::map::LinMap);
                }
            });
        }
        crate::tagged::TAG_RECORD => {
            let sealed = payload as *const u8;
            let named_desc = if sealed.is_null() { std::ptr::null() } else {
                *((sealed.add(16)) as *const *const u8)
            };
            push_json_sealed_struct(out, sealed, named_desc);
        }
        // Functions/iterators and any unknown tag are not JSON values → null.
        _ => out.push_str("null"),
    }
}

/// Emit a finite float as a JSON number; non-finite (NaN/Inf) becomes `null` (matches
/// JSON.stringify, since JSON has no representation for them).
fn push_json_float(out: &mut String, f: f64) {
    if !f.is_finite() {
        out.push_str("null");
    } else {
        fmt_f64_into(out, f);
    }
}

unsafe fn push_json_array(out: &mut String, arr: *const crate::array::LinArray) {
    crate::deep::walk_into_if(crate::deep::array_nests(arr), arr as usize, crate::deep::JSON, || {
        use crate::tagged::*;
        use crate::array::{SEALED_ARRAY_TAG, SEALED_PTR_ARRAY_TAG};
        if arr.is_null() {
            out.push_str("[]");
            return;
        }
        let len = (*arr).len as usize;
        let elem_tag = (*arr).elem_tag;
        out.push('[');
        for i in 0..len {
            if i > 0 {
                out.push(',');
            }
            match elem_tag {
                0xFF => {
                    // Tagged array: elements are TaggedVal structs.
                    let elem = (*arr).data.add(i) as *const TaggedVal;
                    push_json_value(out, elem);
                }
                TAG_INT32 => push_json_int(out, *((*arr).data as *const i32).add(i)),
                TAG_INT64 => push_json_int(out, *((*arr).data as *const i64).add(i)),
                TAG_FLOAT32 => push_json_float(out, f32_display_f64(*((*arr).data as *const f32).add(i))),
                TAG_FLOAT64 => push_json_float(out, *((*arr).data as *const f64).add(i)),
                TAG_BOOL => out.push_str(if *((*arr).data as *const u8).add(i) != 0 { "true" } else { "false" }),
                TAG_UINT8 => push_json_int(out, *((*arr).data as *const u8).add(i)),
                TAG_INT8 => push_json_int(out, *((*arr).data as *const i8).add(i)),
                TAG_UINT16 => push_json_int(out, *((*arr).data as *const u16).add(i)),
                TAG_INT16 => push_json_int(out, *((*arr).data as *const i16).add(i)),
                TAG_UINT32 => push_json_int(out, *((*arr).data as *const u32).add(i)),
                TAG_UINT64 => push_json_int(out, *((*arr).data as *const u64).add(i)),
                SEALED_ARRAY_TAG => {
                    // 0xFE inline packed element: walk descriptor directly, no intermediate LinMap.
                    let payload = ((*arr).data as *const u8).add(i * (*arr).elem_stride as usize);
                    push_json_sealed_payload(out, payload, (*arr).elem_named_desc, !crate::array::elements_are_flat_records(arr));
                }
                SEALED_PTR_ARRAY_TAG => {
                    // 0xFD pointer-backed element: walk struct descriptor directly.
                    let sptr = *(((*arr).data as *const *mut u8).add(i));
                    if sptr.is_null() { out.push_str("null"); } else {
                        let named_desc = *((sptr.add(16)) as *const *const u8);
                        push_json_sealed_struct(out, sptr as *const u8, named_desc);
                    }
                }
                _ => out.push_str("null"),
            }
        }
        out.push(']');
    })
}


/// Emit a `LinMap` as strict JSON in INSERTION order (so a map-backed record serialises in
/// field-declaration order; keys+string values are escaped).
/// Phase 2: `lin_sumnode_materialize` now returns a `*LinMap`, so the json-serializer needs this.
unsafe fn push_json_map(out: &mut String, map: *const crate::map::LinMap) {
    crate::deep::walk_into_if(crate::deep::map_nests(map), map as usize, crate::deep::JSON, || {
        if map.is_null() {
            out.push_str("{}");
            return;
        }
        let len = (*map).len as usize;
        let is_int = crate::map::map_is_int_keyed(map);
        out.push('{');
        if !(*map).order.is_null() {
            for i in 0..len {
                if i > 0 { out.push(','); }
                let raw = crate::map::order_key(map, i);
                let value = if is_int {
                    // Integer keys never need JSON escaping — write the digits directly
                    // into `out` wrapped in quotes, avoiding a per-entry heap allocation.
                    use std::fmt::Write as _;
                    out.push('"');
                    if (*map).key_unsigned() { let _ = write!(out, "{}", raw); } else { let _ = write!(out, "{}", raw as i64); }
                    out.push('"');
                    crate::map::map_value_int(map, raw as i64)
                } else {
                    let key_ptr = raw as *const crate::string::LinString;
                    let key_str = if key_ptr.is_null() { "" } else { (*key_ptr).as_str() };
                    push_json_escaped(out, key_str);
                    crate::map::map_value(map, key_ptr)
                };
                out.push(':');
                push_json_value(out, value.as_ref().map_or(std::ptr::null(), |value| value));
            }
        }
        out.push('}');
    })
}

/// Decode a `UInt8[]` of UTF-8 bytes into a validated `String`. The inverse of `byteAt`:
/// `byteAt` turns a `String` into bytes one at a time; this turns the byte buffer back into a
/// `String`, validating that the bytes are well-formed UTF-8. Returns a boxed `TaggedVal*`:
///   * success → `TAG_STR` box wrapping a fresh +1 `LinString`
///   * invalid UTF-8 → `TAG_MAP` box wrapping the standard `{type:"error",message}` shape
/// This is why the foreign declaration is `=> AnyVal` (a boxed tagged value, re-annotated to
/// `String | Error` in the `std/string.fromUtf8` wrapper): a bare `=> UInt8[]`/`=> String`
/// foreign return cannot carry the Error arm. `arr` may be a raw `LinArray*` or a
/// `TaggedVal*(Array)`; flat `UInt8`/`Int8` buffers are read straight from the data buffer,
/// other element shapes fall back to per-element boxing + truncation (mirrors
/// `lin_fs_write_file_bytes`). The returned box is independently owned by the caller (release
/// with `lin_tagged_release`).
#[no_mangle]
pub unsafe extern "C-unwind" fn lin_string_from_utf8(arr: *const u8) -> *mut u8 {
    use crate::array::{lin_array_get_tagged, lin_array_length, LinArray};
    use crate::fs::make_error_tagged;
    use crate::tagged::{alloc_tagged, TaggedVal, TAG_ARRAY, TAG_UINT8, TAG_INT8};
    if arr.is_null() {
        return make_error_tagged("fromUtf8: null byte array");
    }
    let lin_arr = crate::tagged::list_arg(arr);
    if lin_arr.is_null() {
        return make_error_tagged("fromUtf8: null byte array");
    }
    let len = lin_array_length(lin_arr) as usize;
    if string_len(len).is_none() {
        return make_error_tagged("fromUtf8: more than 4 GB, the most a String can hold");
    }
    let elem_tag = (*lin_arr).elem_tag;
    let boxed: Vec<u8>;
    let bytes: &[u8] = if (elem_tag == TAG_UINT8 || elem_tag == TAG_INT8) && len > 0 {
        std::slice::from_raw_parts((*lin_arr).data as *const u8, len)
    } else {
        // Tagged / wider-element arrays: box each element and truncate to a byte.
        boxed = (0..len as i64)
            .map(|i| {
                let tv_ptr = lin_array_get_tagged(lin_arr, i);
                if tv_ptr.is_null() {
                    return 0u8;
                }
                let payload = (*tv_ptr).payload;
                // Cached-box-safe free: flat-int reads may return an immutable cached static box.
                crate::tagged::lin_tagged_release(tv_ptr as *mut u8);
                payload as u8
            })
            .collect();
        &boxed
    };
    match std::str::from_utf8(bytes) {
        Ok(s) => alloc_tagged(TAG_STR, lin_string_from_bytes(s.as_ptr(), s.len()) as u64),
        Err(_) => make_error_tagged("fromUtf8: invalid UTF-8 byte sequence"),
    }
}

/// UTF-8-encode a string into a fresh flat `UInt8[]` in one bulk copy — the inverse of
/// `lin_string_from_utf8`. Replaces the per-byte `byteAt`+`push` recursion in `std/encoding`
/// (O(n) regrowth, one cached-box round-trip per byte) that feeds every crypto-hash-of-string
/// and the base64 string encoders. Borrows `s` (read-only); returns an OWNED (+1) flat array
/// the caller releases with `lin_array_release`.
#[no_mangle]
pub unsafe extern "C" fn lin_string_utf8_bytes(s: *const LinString) -> *mut crate::array::LinArray {
    use crate::array::{lin_flat_array_alloc_u8, LinArray};
    let len = if s.is_null() { 0 } else { (*s).len as usize };
    // alloc_u8 floors capacity at 4; pass len as the requested cap.
    let arr = lin_flat_array_alloc_u8(len as u64);
    if len > 0 {
        std::ptr::copy_nonoverlapping((*s).data.as_ptr(), (*arr).data as *mut u8, len);
    }
    (*arr).len = len as u64;
    arr as *mut LinArray
}

/// Build a `String` from an `Int32[]` of Unicode code points in one pass — the runtime form of
/// `std/string.fromCodePoints`. Replaces the userland "build a String[] of one-char strings then
/// join" (N small allocs + a join) on the shared tail of every base64/hex/url/form encoder.
/// Each code point is UTF-8-encoded into one growable buffer; invalid code points (negative or
/// not a Unicode scalar value) contribute no bytes, matching `lin_string_from_char_code`'s
/// "" behaviour per element. Borrows `arr`; returns an OWNED (+1) raw `LinString`.
#[no_mangle]
pub unsafe extern "C-unwind" fn lin_string_from_code_points(arr: *const u8) -> *mut LinString {
    use crate::array::{lin_array_get_tagged, lin_array_length, LinArray};
    use crate::tagged::{TaggedVal, TAG_ARRAY};
    if arr.is_null() {
        return lin_string_from_bytes(b"".as_ptr(), 0);
    }
    // `arr` may arrive as a TaggedVal*(Array) or a raw LinArray* (same resolution as fromUtf8).
    let lin_arr = crate::tagged::list_arg(arr);
    if lin_arr.is_null() {
        return lin_string_from_bytes(b"".as_ptr(), 0);
    }
    let len = lin_array_length(lin_arr) as usize;
    // Encoder outputs are ASCII (1 byte/cp), but handle full code points: reserve len bytes and
    // let the buffer grow for any multibyte cp.
    let mut out: Vec<u8> = Vec::with_capacity(len);
    let mut cbuf = [0u8; 4];
    let elem_tag = (*lin_arr).elem_tag;
    if elem_tag == crate::tagged::TAG_INT32 {
        // Flat i32 buffer (the common case — `fromCodePoints` is typed Int32[]): read raw.
        let data = (*lin_arr).data as *const i32;
        let codes: &[i32] = if len == 0 { &[] } else { std::slice::from_raw_parts(data, len) };
        if codes.iter().fold(0, |all, &code| all | code as u32) < 128 {
            checked_len(len);
            let ascii = string_alloc_uninit(len);
            let bytes = (*ascii).data.as_mut_ptr();
            for (i, &code) in codes.iter().enumerate() {
                bytes.add(i).write(code as u8);
            }
            return ascii;
        }
        for i in 0..len {
            push_code_point(&mut out, *data.add(i), &mut cbuf);
        }
    } else {
        // Tagged / other-width arrays: box each element and read its payload as i32.
        for i in 0..len as i64 {
            let tv_ptr = lin_array_get_tagged(lin_arr, i);
            let cp = if tv_ptr.is_null() {
                -1
            } else {
                let payload = (*tv_ptr).payload as i64 as i32;
                // Cached-box-safe free: flat-int reads may return an immutable cached static box.
                crate::tagged::lin_tagged_release(tv_ptr as *mut u8);
                payload
            };
            push_code_point(&mut out, cp, &mut cbuf);
        }
    }
    string_of(&out)
}

/// Append the UTF-8 encoding of `code` to `out`; invalid code points contribute nothing.
#[inline]
fn push_code_point(out: &mut Vec<u8>, code: i32, cbuf: &mut [u8; 4]) {
    if code < 0 {
        return;
    }
    if let Some(c) = char::from_u32(code as u32) {
        out.extend_from_slice(c.encode_utf8(cbuf).as_bytes());
    }
}

/// Serialize ANY Lin value (passed as a boxed TaggedVal*) to a strict, valid JSON string.
///
/// OWNERSHIP: this BORROWS `tagged` (a read-only walk) and returns a freshly-allocated OWNED
/// (+1) LinString the caller must release. It never retains/releases the input and never frees
/// anything it did not allocate — so, unlike `lin_tagged_to_string`'s TAG_STR fast path, there
/// is no aliasing of the input string and thus no double-free risk on the input.
#[no_mangle]
pub unsafe extern "C-unwind" fn lin_to_json(tagged: *const TaggedVal) -> *mut LinString {
    let mut out = String::new();
    push_json_value(&mut out, tagged);
    string_of(out.as_bytes())
}

// ---------------------------------------------------------------------------
// Growable string builder — used by the fused map→join lowering to accumulate
// the joined result in a single amortized buffer (no intermediate String[]).
// The opaque pointer is a heap-allocated Vec<u8> behind a thin wrapper.
// ---------------------------------------------------------------------------

#[repr(C)]
pub struct LinStrBuf {
    bytes: Vec<u8>,
}

/// Allocate a new growable string buffer.  Returns an opaque pointer.
#[no_mangle]
pub unsafe extern "C" fn lin_strbuf_new() -> *mut LinStrBuf {
    let b = Box::new(LinStrBuf { bytes: Vec::with_capacity(64) });
    Box::into_raw(b)
}

/// Append the bytes of `s` into `buf`, then release `s` (dec refcount, free if zero).
/// `s` must be a valid, OWNED (+1) LinString pointer.
#[no_mangle]
pub unsafe extern "C" fn lin_strbuf_push_owned(buf: *mut LinStrBuf, s: *mut LinString) {
    if !s.is_null() {
        let bytes = std::slice::from_raw_parts((*s).data.as_ptr(), (*s).len as usize);
        (*buf).bytes.extend_from_slice(bytes);
        lin_string_release(s);
    }
}

/// Append bytes from a BORROWED LinString into `buf` (no release — caller owns `s`).
/// Used for the separator between elements.
#[no_mangle]
pub unsafe extern "C" fn lin_strbuf_push_borrow(buf: *mut LinStrBuf, s: *const LinString) {
    if !s.is_null() && (*s).len > 0 {
        let bytes = std::slice::from_raw_parts((*s).data.as_ptr(), (*s).len as usize);
        (*buf).bytes.extend_from_slice(bytes);
    }
}

/// Discard a buffer that will never be finished: a fault is unwinding the frame that made it.
#[no_mangle]
pub unsafe extern "C" fn lin_strbuf_free(buf: *mut LinStrBuf) {
    drop(Box::from_raw(buf));
}

/// Materialise the buffer into a fresh owned (+1) LinString, then free the buffer.
/// Returns a null pointer for an empty buffer (represents "").
#[no_mangle]
pub unsafe extern "C-unwind" fn lin_strbuf_finish(buf: *mut LinStrBuf) -> *mut LinString {
    let b = Box::from_raw(buf);
    string_of(&b.bytes)
}

/// Append the decimal representation of `n` directly into `buf` — no intermediate `LinString`.
/// Used by the interp-join fusion to avoid a per-fragment alloc for integer interpolation parts.
#[no_mangle]
pub unsafe extern "C" fn lin_strbuf_push_i64(buf: *mut LinStrBuf, n: i64) {
    let len = dec_len_i64(n);
    let bytes = &mut (*buf).bytes;
    bytes.reserve(len);
    let at = bytes.len();
    write_i64_at(bytes.as_mut_ptr().add(at), len, n);
    bytes.set_len(at + len);
}

/// [`lin_strbuf_push_i64`] for a `UInt64`, whose upper half an `i64` would print as negative.
#[no_mangle]
pub unsafe extern "C" fn lin_strbuf_push_u64(buf: *mut LinStrBuf, n: u64) {
    let len = dec_len_u64(n);
    let bytes = &mut (*buf).bytes;
    bytes.reserve(len);
    let at = bytes.len();
    write_u64_at(bytes.as_mut_ptr().add(at), len, n);
    bytes.set_len(at + len);
}

/// Append the `"true"` or `"false"` representation of `b` directly into `buf`.
#[no_mangle]
pub unsafe extern "C" fn lin_strbuf_push_bool(buf: *mut LinStrBuf, b: bool) {
    let s = if b { b"true" as &[u8] } else { b"false" as &[u8] };
    (*buf).bytes.extend_from_slice(s);
}

#[cfg(test)]
mod replace_tests {
    use super::{rfind_bytes, split_parts};

    /// `lin_string_replace` over Rust strings.
    fn replaced(haystack: &str, needle: &str, with: &str) -> String {
        unsafe {
            let parts = [haystack, needle, with].map(|t| super::lin_string_from_bytes(t.as_ptr(), t.len()));
            let made = super::lin_string_replace(parts[0], parts[1], parts[2]);
            let out = (*made).as_str().to_string();
            for s in parts.into_iter().chain([made]) {
                super::lin_string_release(s);
            }
            out
        }
    }

    /// Either side of the length up to which the search is done in place, with near-matches, matches
    /// at both ends and text outside ASCII.
    #[test]
    fn replaced_agrees_with_str_replace() {
        let pieces = ["a", "aa", "aab", "é", "日本", "x", ""];
        let needles = ["a", "aab", "aaaa", "é", "本x", "日本", "zz"];
        let mut haystacks = vec![String::new(), "a".repeat(5000) + "b", "aab".repeat(400)];
        for len in [1, 2, 7, 20, 63, 64, 65, 66, 200] {
            for start in 0..pieces.len() {
                let mut h = String::new();
                let mut i = start;
                while h.len() < len {
                    h.push_str(pieces[i % pieces.len()]);
                    i += 3;
                }
                haystacks.push(h);
            }
        }
        for h in &haystacks {
            for needle in needles {
                for with in ["", "b", "ééé"] {
                    assert_eq!(replaced(h, needle, with), h.replace(needle, with), "{h:?} {needle:?} {with:?}");
                }
            }
            for needle in needles.into_iter().chain(["", "aaaaaaaaaa", "b é"]) {
                assert_eq!(rfind_bytes(h, needle), h.rfind(needle), "{h:?} {needle:?}");
                if needle.is_empty() {
                    continue;
                }
                let mut parts = Vec::new();
                split_parts(h, needle, |p| {
                    parts.push(p);
                    true
                });
                assert_eq!(parts, h.split(needle).collect::<Vec<_>>(), "{h:?} {needle:?}");
                for wanted in 1..parts.len().min(4) {
                    let mut first = Vec::new();
                    split_parts(h, needle, |p| {
                        first.push(p);
                        first.len() < wanted
                    });
                    assert_eq!(first, parts[..wanted], "{h:?} {needle:?}");
                }
            }
        }
    }
}

#[cfg(test)]
mod strbuf_push_i64_tests {
    use super::*;

    #[test]
    fn push_i64_matches_display_for_edge_values() {
        let values = [0i64, 1, -1, 9, 10, 99, 100, 12345, -12345, i64::MAX, i64::MIN, 1_000_000_007, -9_000_000_000];
        unsafe {
            let buf = lin_strbuf_new();
            let mut expected = String::new();
            for v in values {
                lin_strbuf_push_i64(buf, v);
                expected.push_str(&v.to_string());
                expected.push(';');
                (*buf).bytes.push(b';');
            }
            assert_eq!(std::str::from_utf8(&(*buf).bytes).unwrap(), expected);
            drop(Box::from_raw(buf));
        }
    }
}

#[cfg(test)]
mod ascii_state_tests {
    use super::*;

    #[test]
    fn codepoint_count_matches_chars_over_every_length_and_alignment() {
        let sample = "aé€😀zZ0 üñ𝒳!";
        let mut text = String::new();
        for _ in 0..12 {
            text.push_str(sample);
        }
        for start in 0..text.len() {
            if !text.is_char_boundary(start) {
                continue;
            }
            for end in start..=text.len() {
                if !text.is_char_boundary(end) {
                    continue;
                }
                let sub = &text[start..end];
                assert_eq!(count_codepoints(sub.as_bytes()), sub.chars().count(), "{sub:?}");
                unsafe {
                    let s = lin_string_from_bytes(sub.as_ptr(), sub.len());
                    assert_eq!(lin_string_length(s) as usize, sub.chars().count());
                    lin_string_release(s);
                }
            }
        }
    }

    #[test]
    fn long_ascii_string_caches_its_state() {
        unsafe {
            let bytes = vec![b'a'; 100];
            let s = lin_string_from_bytes(bytes.as_ptr(), 100);
            assert_eq!(LinString::load_hash(s), 0);
            assert_eq!(LinString::is_ascii_cached(s, false), None);
            assert_eq!(LinString::is_ascii_cached(s, true), Some(true));
            assert_ne!(LinString::load_hash(s), 0);
            assert_eq!(LinString::is_ascii_cached(s, false), Some(true));
            assert_eq!(lin_string_char_code(s, 50), 97);
            assert_eq!(lin_string_length(s), 100);
        }
    }

    #[test]
    fn one_shot_operations_do_not_hash_a_large_string() {
        unsafe {
            let bytes = vec![b'a'; 100_000];
            let s = lin_string_from_bytes(bytes.as_ptr(), bytes.len());
            assert_eq!(lin_string_char_code(s, 5000), 97);
            assert_eq!(lin_string_char_at(s, 6000) as usize != 0, true);
            assert_eq!(LinString::load_hash(s), 0);
        }
    }

    #[test]
    fn repeated_operations_on_one_string_eventually_cache_the_state() {
        unsafe {
            let bytes = vec![b'a'; 100_000];
            let s = lin_string_from_bytes(bytes.as_ptr(), bytes.len());
            for i in 0..2000 {
                assert_eq!(lin_string_char_code(s, 2000 + i), 97);
            }
            assert_ne!(LinString::load_hash(s), 0);
        }
    }

    #[test]
    fn alternating_between_strings_caches_both() {
        unsafe {
            let bytes = vec![b'a'; 100_000];
            let a = lin_string_from_bytes(bytes.as_ptr(), bytes.len());
            let b = lin_string_from_bytes(bytes.as_ptr(), bytes.len());
            for i in 0..4000 {
                assert_eq!(lin_string_char_code(a, 2000 + i), 97);
                assert_eq!(lin_string_char_code(b, 2000 + i), 97);
            }
            assert_ne!(LinString::load_hash(a), 0);
            assert_ne!(LinString::load_hash(b), 0);
        }
    }

    #[test]
    fn non_ascii_string_caches_its_state() {
        unsafe {
            let text = "h\u{e9}llo";
            let s = lin_string_from_bytes(text.as_ptr(), text.len());
            assert_eq!(LinString::is_ascii_cached(s, true), Some(false));
            assert_eq!(lin_string_length(s), 5);
            assert_eq!(lin_string_char_code(s, 1), 0xe9);
        }
    }
}

#[cfg(test)]
mod hash_cache_tests {
    use super::*;

    #[test]
    fn get_or_init_hash_fills_cache() {
        unsafe {
            let s = lin_string_from_bytes(b"hash me please".as_ptr(), 14);
            LinString::store_hash(s, 0);
            let h = LinString::get_or_init_hash(s);
            assert_ne!(h, 0);
            assert_eq!(LinString::load_hash(s), h);
            assert_eq!(h, string_hash_word(b"hash me please"));
            assert_eq!(LinString::get_or_init_hash(s), h);
            lin_string_release(s);
        }
    }

    #[test]
    fn map_lookup_fills_key_hash_cache() {
        use crate::map::{lin_map_alloc, lin_map_release, lin_map_set, map_value, KEY_KIND_STRING};
        use crate::tagged::{TaggedVal, TAG_INT32};
        unsafe {
            let m = lin_map_alloc(0, KEY_KIND_STRING);
            let other = lin_string_from_bytes(b"other".as_ptr(), 5);
            lin_map_set(m, other, &TaggedVal { tag: TAG_INT32, _pad: [0; 7], payload: 1 });
            let k = lin_string_from_bytes(b"cached".as_ptr(), 6);
            LinString::store_hash(k, 0);
            let _ = map_value(m, k);
            assert_ne!(LinString::load_hash(k), 0, "lookup must write the computed hash back into the key");
            lin_string_release(k);
            lin_string_release(other);
            lin_map_release(m);
        }
    }

    #[test]
    fn concurrent_hash_fill_agrees() {
        unsafe {
            let s = lin_string_from_bytes(vec![b'z'; 4096].as_ptr(), 4096);
            let addr = s as usize;
            let handles: Vec<_> = (0..4)
                .map(|_| std::thread::spawn(move || LinString::get_or_init_hash(addr as *const LinString)))
                .collect();
            let hs: Vec<u64> = handles.into_iter().map(|h| h.join().unwrap()).collect();
            assert!(hs.iter().all(|&h| h == hs[0] && h != 0));
            assert_eq!(LinString::load_hash(s), hs[0]);
            lin_string_release(s);
        }
    }
}

#[cfg(test)]
mod build_parts_tests {
    use super::*;

    fn reference_f64(f: f64) -> String {
        if f.fract() == 0.0 && f.abs() < 1e15 { format!("{:.1}", f) } else { format!("{}", f) }
    }

    #[test]
    fn integral_floats_match_the_one_decimal_form() {
        let edges = [0.0, -0.0, 1.0, -1.0, 250.0, 999_999_999_999_999.0, -999_999_999_999_999.0, 1e15, -1e15, 2f64.powi(49)];
        let spread = (0..20_000i64).map(|i| (i.wrapping_mul(0x9E37_79B9_7F4A_7C15u64 as i64) >> (i % 50 + 14)) as f64);
        for f in edges.into_iter().chain(spread) {
            let mut out = String::new();
            push_json_float(&mut out, f);
            assert_eq!(out, reference_f64(f), "{f:e}");
        }
    }

    unsafe fn build_one(kind: u8, val: u64) -> String {
        let kinds = [kind];
        let vals = [val];
        let s = lin_string_build_parts(kinds.as_ptr(), vals.as_ptr(), 1);
        let out = (*s).as_str().to_string();
        lin_string_release(s);
        out
    }

    #[test]
    fn scalar_formatters_match_std_formatting() {
        let ints = [0i64, 1, -1, 9, 10, -10, 99, 100, 101, -100, 999, 10000, 12345, i64::MAX, i64::MIN, i64::MIN + 1];
        let floats = [0.0, -0.0, 1.0, -1.0, 0.5, 2.5e-5, 1e14, 999999999999999.0, 1e15, 1e21, 123456.789, f64::MAX, f64::MIN, 5e-324, f64::NAN, f64::INFINITY, f64::NEG_INFINITY];
        unsafe {
            for &n in &ints {
                assert_eq!(build_one(PART_I64, n as u64), n.to_string());
                let t = lin_int_to_string(n);
                assert_eq!((*t).as_str(), n.to_string());
                lin_string_release(t);
            }
            for &u in &[0u64, 7, u64::MAX, u64::MAX / 3] {
                assert_eq!(build_one(PART_U64, u), u.to_string());
                let t = lin_uint_to_string(u);
                assert_eq!((*t).as_str(), u.to_string());
                lin_string_release(t);
            }
            for &f in &floats {
                let want = if f.is_nan() || f.is_infinite() { format!("{}", f) } else { reference_f64(f) };
                assert_eq!(build_one(PART_F64, f.to_bits()), want);
                let t = lin_float_to_string(f);
                assert_eq!((*t).as_str(), want);
                lin_string_release(t);
            }
            assert_eq!(build_one(PART_BOOL, 1), "true");
            assert_eq!(build_one(PART_BOOL, 0), "false");
            assert_eq!(build_one(PART_F32, 0.1f32.to_bits() as u64), "0.1");
        }
    }
}

#[cfg(test)]
mod byte_slice_tests {
    use super::*;

    unsafe fn text(p: *const LinString) -> Vec<u8> {
        std::slice::from_raw_parts((*p).data.as_ptr(), (*p).len as usize).to_vec()
    }

    #[test]
    fn a_one_byte_ascii_slice_is_the_shared_immortal_string() {
        unsafe {
            let s = lin_string_from_bytes(b"2+3".as_ptr(), 3);
            let a = lin_string_byte_slice(s, 1, 2);
            assert_eq!(text(a), b"+");
            assert_eq!(a, lin_string_char_at(s, 1));
            assert_eq!((*a).refcount, IMMORTAL_RC);
            lin_string_release(a);
            assert_eq!(text(lin_string_byte_slice(s, 0, 1)), b"2");
        }
    }

    #[test]
    fn other_slices_are_fresh_strings_with_the_right_bytes() {
        unsafe {
            let s = lin_string_from_bytes("a\u{e9}bcd".as_bytes().as_ptr(), 6);
            let empty = lin_string_byte_slice(s, 3, 3);
            assert_eq!((*empty).len, 0);
            assert_eq!((*empty).refcount, 1);
            let two = lin_string_byte_slice(s, 3, 5);
            assert_eq!(text(two), b"bc");
            assert_eq!((*two).refcount, 1);
            let accented = lin_string_byte_slice(s, 1, 3);
            assert_eq!((*accented).refcount, 1);
            assert_eq!(text(accented), "\u{e9}".as_bytes());
        }
    }
}

#[cfg(test)]
mod shared_cursor_tests {
    use super::*;

    fn text(seed: u32) -> String {
        (0..40).map(|i| ['a', '\u{e9}', '\u{20ac}', '\u{1f600}', 'z'][((i * 7 + seed) % 5) as usize]).collect()
    }

    unsafe fn make(s: &str) -> *mut LinString {
        let p = lin_string_from_bytes(s.as_ptr(), s.len());
        LinString::is_ascii_cached(p, true);
        p
    }

    /// Every index forwards, backwards and at jumps, plus a slice at each.
    unsafe fn check(s: *const LinString, want: &str) {
        let chars: Vec<char> = want.chars().collect();
        let n = chars.len() as i32;
        let jumps = (0..n).map(|i| (i * 37 + 11) % n);
        for i in (0..n).chain((0..n).rev()).chain(jumps) {
            assert_eq!(lin_string_char_code(s, i), chars[i as usize] as i32);
            assert_eq!(lin_string_char_code(s, i - n), chars[i as usize] as i32);
            let end = (i + 3).min(n);
            let slice: String = chars[i as usize..end as usize].iter().collect();
            assert_eq!(codepoint_slice_str(s, i, end), slice);
        }
        assert_eq!(lin_string_length(s), n);
    }

    #[test]
    fn decode_at_reads_every_scalar_value() {
        for c in (0..=0x10FFFF).filter_map(char::from_u32) {
            let mut buf = [0; 4];
            let bytes = c.encode_utf8(&mut buf).as_bytes();
            assert_eq!(decode_at(bytes, 0, bytes.len()), Some(c));
            assert_eq!(decode_at(&bytes[..bytes.len() - 1], 0, bytes.len()), None);
        }
    }

    /// A string already known to be ASCII answers as one that is not yet known, at every pair of
    /// indices, out of range and reversed ones included.
    #[test]
    fn a_known_ascii_string_slices_as_an_unknown_one() {
        let want = "12 + 345";
        unsafe {
            let known = make(want);
            for start in -10..11 {
                for end in -10..11 {
                    let unknown = lin_string_from_bytes(want.as_ptr(), want.len());
                    assert_eq!(codepoint_slice_str(known, start, end), codepoint_slice_str(unknown, start, end), "{start} {end}");
                    lin_string_release(unknown);
                }
            }
            lin_string_release(known);
        }
    }

    #[test]
    fn a_stale_cursor_only_reads_whole_characters() {
        let want = text(0);
        unsafe {
            let s = make(&want);
            let len = (*s).len;
            let inside = (0..len as usize).filter(|&i| !want.is_char_boundary(i)).map(|i| i as u32);
            let bytes: Vec<u32> = inside.chain([len + 1, u32::MAX]).collect();
            for byte in bytes {
                for (cp, count) in [(0, 0), (3, 2), (20, len), (len, COUNT_UNKNOWN), (u32::MAX - 1, u32::MAX - 1)] {
                    for index in [-30, -1, 0, 3, 19, 20, 21, 39, 500] {
                        let stale = Cursor { addr: s as usize, word: LinString::load_hash(s), len, count, cp, byte };
                        let plant = || CURSORS.with(|c| c.set([stale, NO_CURSOR, NO_CURSOR, NO_CURSOR]));
                        plant();
                        let code = lin_string_char_code(s, index);
                        assert!(code == -1 || want.chars().any(|c| c as i32 == code), "{code:#x}");
                        plant();
                        let slice = codepoint_slice_str(s, index, 25);
                        assert!(std::str::from_utf8(slice.as_bytes()).is_ok());
                        assert!(slice.len() <= len as usize);
                    }
                }
            }
            CURSORS.with(|c| c.set([NO_CURSOR; CURSOR_SLOTS]));
            lin_string_release(s);
        }
    }

    #[test]
    fn one_string_indexed_from_several_threads() {
        let want = text(1);
        unsafe {
            // Not yet known to be non-ASCII, so the threads also race to compute the hash word.
            let s = lin_string_from_bytes(want.as_ptr(), want.len());
            let addr = s as usize;
            std::thread::scope(|scope| {
                for _ in 0..8 {
                    scope.spawn(|| check(addr as *const LinString, &want));
                }
            });
            lin_string_release(s);
        }
    }

    #[test]
    fn strings_freed_by_another_thread_while_both_index() {
        use std::sync::mpsc::channel;
        let (give, take) = channel::<(usize, String)>();
        let (maker_done, maker_wait) = channel::<()>();
        let (freed, freed_wait) = channel::<()>();
        std::thread::scope(|scope| {
            scope.spawn(move || {
                for (addr, want) in take {
                    unsafe { check(addr as *const LinString, &want) };
                    maker_wait.recv().unwrap();
                    unsafe { lin_string_release(addr as *mut LinString) };
                    freed.send(()).unwrap();
                }
            });
            for round in 0..50 {
                // Same byte length every round, so the allocator tends to hand back the same address
                // while this thread still holds a cursor for it.
                let want = text(round);
                unsafe {
                    let s = make(&want);
                    give.send((s as usize, want.clone())).unwrap();
                    check(s, &want);
                }
                maker_done.send(()).unwrap();
                freed_wait.recv().unwrap();
            }
            drop(give);
        });
    }
}

#[cfg(test)]
mod cursor_tests {
    use super::*;

    unsafe fn lin(s: &str) -> *mut LinString {
        lin_string_from_bytes(s.as_ptr(), s.len())
    }

    unsafe fn check(s: *const LinString, chars: &[char]) {
        let n = chars.len() as i32;
        assert_eq!(lin_string_length(s), n);
        // Forwards, backwards, then jumps.
        let jumps = (0..400).map(|i| (i * 7919 + 13) % (n + 5) - 2);
        for i in (0..n).chain((0..n).rev()).chain(jumps).chain([-n, -n - 1, n, n + 1]) {
            let j = if i < 0 { i + n } else { i };
            let want = usize::try_from(j).ok().and_then(|j| chars.get(j)).map_or(-1, |&c| c as i32);
            assert_eq!(lin_string_char_code(s, i), want, "charCode {i}");
        }
        for (a, b) in [(0, 3), (5, 2), (n - 4, n), (-3, n), (7, n + 10), (n / 2, n / 2 + 9)] {
            let clamp = |i: i32| (if i < 0 { i + n } else { i }).clamp(0, n) as usize;
            let want: String = chars[clamp(a)..clamp(b).max(clamp(a))].iter().collect();
            assert_eq!(codepoint_slice_str(s, a, b), want, "slice {a} {b}");
        }
    }

    #[test]
    fn cursor_agrees_with_a_walk_from_the_start() {
        unsafe {
            let texts = ["ab\u{e9}\u{20ac}\u{1f600}z".repeat(40), "\u{1f600}".repeat(90), "x".repeat(100) + "\u{e9}"];
            // Several live strings in turn, more than there are cursors.
            let strings: Vec<_> = texts.iter().chain(&texts).map(|t| (lin(t), t.chars().collect::<Vec<_>>())).collect();
            for _ in 0..2 {
                for (s, chars) in &strings {
                    check(*s, chars);
                }
            }
            for (s, _) in strings {
                lin_string_release(s);
            }
        }
    }

    #[test]
    fn a_slice_of_a_known_ascii_string_agrees_at_every_bound() {
        unsafe {
            let s = lin("12, 345, -6");
            assert_eq!(LinString::is_ascii_cached(s, true), Some(true));
            let chars: Vec<char> = (*s).as_str().chars().collect();
            let n = chars.len() as i32;
            for a in -n - 2..n + 3 {
                for b in -n - 2..n + 3 {
                    let clamp = |i: i32| (if i < 0 { i + n } else { i }).clamp(0, n) as usize;
                    let want: String = chars[clamp(a)..clamp(b).max(clamp(a))].iter().collect();
                    assert_eq!(codepoint_slice_str(s, a, b), want, "slice {a} {b}");
                }
            }
            lin_string_release(s);
        }
    }

    #[test]
    fn a_reused_address_does_not_keep_the_old_position() {
        unsafe {
            for round in 0..50 {
                let text = if round % 2 == 0 { "\u{e9}a".repeat(60) } else { "a\u{e9}".repeat(60) };
                let chars: Vec<char> = text.chars().collect();
                let s = lin(&text);
                check(s, &chars);
                lin_string_release(s);
            }
        }
    }
}

#[cfg(test)]
mod char_index_tests {
    use super::*;

    /// Up to `bytes` bytes of characters one to four bytes long, after `ascii` bytes of ASCII.
    fn text(random: &mut impl FnMut(usize) -> usize, bytes: usize, ascii: usize) -> String {
        let mut text = "x".repeat(ascii.min(bytes));
        // Some strings are all ASCII, some all of one width.
        let kinds = random(6);
        loop {
            let kind = if kinds < 4 { kinds } else { random(4) };
            let c = ['a', '\u{e9}', '\u{20ac}', '\u{1f600}'][kind];
            if text.len() + c.len_utf8() > bytes {
                return text;
            }
            text.push(c);
        }
    }

    fn generator(mut state: u64) -> impl FnMut(usize) -> usize {
        move |below| {
            state ^= state << 13;
            state ^= state >> 7;
            state ^= state << 17;
            (state % below as u64) as usize
        }
    }

    /// The string of `text`, with its ASCII state computed or not.
    unsafe fn lin(text: &str, known: bool) -> *mut LinString {
        let s = lin_string_from_bytes(text.as_ptr(), text.len());
        if known {
            LinString::is_ascii_cached(s, true);
        }
        s
    }

    unsafe fn taken(s: *mut LinString) -> String {
        let text = (*s).as_str().to_owned();
        lin_string_release(s);
        text
    }

    #[test]
    fn byte_of_char_finds_every_character() {
        let mut random = generator(0x9E37_79B9_7F4A_7C15);
        for bytes in 0..=200 {
            let text = text(&mut random, bytes, 0);
            let starts: Vec<usize> = text.char_indices().map(|(at, _)| at).collect();
            for n in (0..starts.len() + 20).chain([usize::MAX]) {
                assert_eq!(byte_of_char(text.as_bytes(), n), starts.get(n).copied().unwrap_or(text.len()), "{n} of {text:?}");
            }
        }
    }

    #[test]
    fn searching_from_a_position_agrees_with_a_list_of_characters() {
        let mut random = generator(0x8C3F_1A77_05D9_B261);
        for _ in 0..40 {
            // Two strings used in turn, so that each search finds the other's cursor in front.
            let size = 70 + random(300);
            let texts: Vec<String> = (0..2).map(|_| text(&mut random, size, 0)).collect();
            let chars: Vec<Vec<char>> = texts.iter().map(|t| t.chars().collect()).collect();
            unsafe {
                let strings: Vec<_> = texts.iter().map(|t| lin(t, false)).collect();
                for step in 0..600i32 {
                    let which = random(2);
                    let (s, have) = (strings[which], &chars[which]);
                    let n = have.len() as i32;
                    let from = match step / 200 {
                        0 => step - 3,
                        1 => n + 3 - (step - 200),
                        _ => random(n as usize + 40) as i32 - 20,
                    };
                    let wanted: String = match random(6) {
                        0 => String::new(),
                        1 => "no such text".into(),
                        _ => {
                            let at = random(have.len());
                            have[at..(at + 1 + random(3)).min(have.len())].iter().collect()
                        }
                    };
                    let w: Vec<char> = wanted.chars().collect();
                    let found = |i: &usize| have[*i..].starts_with(&w);
                    let first = (from.clamp(0, n) as usize..=have.len()).find(found);
                    let last = (from >= 0).then(|| (0..=(from.min(n)) as usize).rev().find(found)).flatten();
                    let needle = lin(&wanted, false);
                    assert_eq!(lin_string_index_of_from(s, needle, from), first.map_or(-1, |i| i as i32), "{wanted:?} from {from} in {have:?}");
                    assert_eq!(lin_string_last_index_of_from(s, needle, from), last.map_or(-1, |i| i as i32), "{wanted:?} back from {from} in {have:?}");
                    lin_string_release(needle);
                }
                for s in strings {
                    lin_string_release(s);
                }
            }
        }
    }

    #[test]
    fn replacing_one_match_changing_case_and_searching_back_agree_with_std() {
        let mut random = generator(0x6A09_E667_F3BC_C908);
        let pieces = ["a", "B", "c", "ab", " ", "1", "\u{e9}", "\u{df}", "\u{130}", "\u{1f600}"];
        for _ in 0..20_000 {
            let mut make = |most: usize| (0..random(most)).map(|_| pieces[random(pieces.len())]).collect::<String>();
            let (text, pattern, with) = (make(60), make(3), make(3));
            unsafe {
                let (s, p, w) = (lin(&text, false), lin(&pattern, false), lin(&with, false));
                assert_eq!(taken(lin_string_replace_first(s, p, w)), text.replacen(&pattern, &with, 1), "{text:?} {pattern:?} {with:?}");
                assert_eq!(taken(lin_string_to_upper(s)), text.to_uppercase(), "{text:?}");
                assert_eq!(taken(lin_string_to_lower(s)), text.to_lowercase(), "{text:?}");
                assert_eq!(rfind_bytes(&text, &pattern), text.rfind(&pattern), "{text:?} {pattern:?}");
                for held in [s, p, w] {
                    lin_string_release(held);
                }
            }
        }
    }

    #[test]
    fn repeating_writes_every_copy() {
        for text in ["", "a", "ab\u{e9}", "0123456789"] {
            for count in [-1, 0, 1, 2, 3, 7, 8, 100] {
                unsafe {
                    let s = lin(text, false);
                    assert_eq!(taken(lin_string_repeat(s, count)), text.repeat(count.max(0) as usize));
                    lin_string_release(s);
                }
            }
        }
    }

    #[test]
    fn indexing_agrees_with_a_list_of_characters() {
        let mut random = generator(0x2545_F491_4F6C_DD1D);
        for round in 0..600 {
            let bytes = random(201);
            let ascii = if round % 3 == 0 { random(bytes + 1) } else { 0 };
            let want = text(&mut random, bytes, ascii);
            let chars: Vec<char> = want.chars().collect();
            let n = chars.len() as i32;
            let at = |i: i32| usize::try_from(if i < 0 { i + n } else { i }).ok().and_then(|i| chars.get(i).copied());
            let cut = |a: i32, b: i32| {
                let clamp = |i: i32| (i as i64 + if i < 0 { n as i64 } else { 0 }).clamp(0, n as i64) as usize;
                chars[clamp(a)..clamp(b).max(clamp(a))].iter().collect::<String>()
            };
            let indices: Vec<i32> = (-n - 3..n + 3).chain([i32::MIN, i32::MAX]).collect();
            unsafe {
                for known in [false, true] {
                    // One string reused, and a new one per index so that each read starts unrecorded.
                    let s = lin(&want, known);
                    assert_eq!(lin_string_length(s), n);
                    for &i in &indices {
                        let fresh = lin(&want, known);
                        let code = at(i).map_or(-1, |c| c as i32);
                        assert_eq!(lin_string_char_code(s, i), code, "charCode {i} of {want:?}");
                        assert_eq!(lin_string_char_code(fresh, i), code, "charCode {i} of {want:?}");
                        let one = at(i).map_or(String::new(), String::from);
                        assert_eq!(taken(lin_string_char_at(s, i)), one, "at {i} of {want:?}");
                        lin_string_release(fresh);
                    }
                    for &a in &indices {
                        let near = a.saturating_add(random(9) as i32 - 2);
                        let any = indices[random(indices.len())];
                        for b in [near, any, n, -1] {
                            let fresh = lin(&want, known);
                            assert_eq!(codepoint_slice_str(fresh, a, b), cut(a, b), "slice {a} {b} of {want:?}");
                            assert_eq!(taken(lin_string_slice(s, a, b)), cut(a, b), "slice {a} {b} of {want:?}");
                            lin_string_release(fresh);
                        }
                    }
                    for needle in ["a", "\u{e9}", "\u{20ac}a", "\u{1f600}", "x", "q", ""] {
                        let part: Vec<char> = needle.chars().collect();
                        let found: Vec<i32> = (0..=chars.len())
                            .filter(|&i| chars[i..].starts_with(&part))
                            .map(|i| i as i32)
                            .collect();
                        let pattern = lin(needle, known);
                        assert_eq!(lin_string_index_of(s, pattern), found.first().map_or(-1, |&i| i));
                        assert_eq!(lin_string_last_index_of(s, pattern), found.last().map_or(-1, |&i| i));
                        for &i in &indices {
                            let after = found.iter().find(|&&f| f >= i.clamp(0, n)).map_or(-1, |&f| f);
                            assert_eq!(lin_string_index_of_from(s, pattern, i), after, "indexOf {needle:?} {i} of {want:?}");
                            let before = found.iter().rev().find(|&&f| f <= i).map_or(-1, |&f| f);
                            assert_eq!(lin_string_last_index_of_from(s, pattern, i), before, "lastIndexOf {needle:?} {i} of {want:?}");
                        }
                        lin_string_release(pattern);
                    }
                    let pad = lin("-\u{e9}\u{1f600}", known);
                    for needed in 0..8 {
                        let fill: String = "-\u{e9}\u{1f600}".chars().cycle().take(needed as usize).collect();
                        assert_eq!(taken(string_pad(s, pad, needed, false)), format!("{fill}{want}"));
                        assert_eq!(taken(string_pad(s, pad, needed, true)), format!("{want}{fill}"));
                    }
                    lin_string_release(pad);
                    lin_string_release(s);
                }
            }
        }
    }
}

#[cfg(test)]
mod int_to_string_tests {
    use super::*;

    #[test]
    fn digits_match_the_formatter_at_every_length() {
        let mut values = vec![0i64, -1, i64::MIN, i64::MAX, 65535, 65536];
        for k in 0..19 {
            let p = 10i64.pow(k);
            values.extend([p - 1, p, p + 1, -p, 1 - p]);
        }
        for v in values {
            unsafe {
                let s = lin_int_to_string(v);
                assert_eq!((*s).as_str(), v.to_string());
                lin_string_release(s);
                let u = lin_uint_to_string(v as u64);
                assert_eq!((*u).as_str(), (v as u64).to_string());
                lin_string_release(u);
            }
        }
    }
}

#[cfg(test)]
mod json_escape_tests {
    use super::json_escape_at;

    #[test]
    fn finds_the_first_byte_to_escape_at_every_position() {
        let plain = |b: &u8| *b >= 0x20 && *b != b'"' && *b != b'\\';
        for special in 0..=255u8 {
            for len in 0..52 {
                for at in 0..len {
                    let mut bytes = vec![b'a'; len];
                    bytes[at] = special;
                    assert_eq!(json_escape_at(&bytes), bytes.iter().position(|b| !plain(b)));
                }
            }
        }
    }
}

#[cfg(test)]
mod search_tests {
    use super::{find_bytes, rfind_bytes};

    /// `lin_string_replace` over Rust strings.
    fn replaced(haystack: &str, needle: &str, with: &str) -> String {
        unsafe {
            let parts = [haystack, needle, with].map(|t| super::lin_string_from_bytes(t.as_ptr(), t.len()));
            let made = super::lin_string_replace(parts[0], parts[1], parts[2]);
            let out = (*made).as_str().to_string();
            for s in parts.into_iter().chain([made]) {
                super::lin_string_release(s);
            }
            out
        }
    }

    #[test]
    fn searches_agree_with_std() {
        let long = "ab,é€,ab ".repeat(40);
        let mid = "abcdefgh,abcdefgh";
        let runs = "aaaaa\r\n\r".repeat(9);
        for haystack in ["", "a", ",", "a,b,,c", "éa€a", "aaa", runs.as_str(), &mid[..16], mid, &long[..32], long.as_str()] {
            for needle in ["", "a", "aa", "\r\n", ",", " ", "#", "ab", "é", "€,a", "ab ab", "nowhere"] {
                assert_eq!(find_bytes(haystack, needle), haystack.find(needle), "{haystack:?} {needle:?}");
                assert_eq!(rfind_bytes(haystack, needle), haystack.rfind(needle), "{haystack:?} {needle:?}");
                assert_eq!(replaced(haystack, needle, "xy"), haystack.replace(needle, "xy"), "{haystack:?} {needle:?}");
            }
        }
    }

    /// Lengths either side of each searcher's limit, with texts that keep nearly matching and needles
    /// planted at both ends, across block boundaries and not at all.
    #[test]
    fn long_searches_agree_with_std() {
        let fills = ["a", "ab", "aab", "é€a", "the quick brown fox "];
        let needles = [
            "ab", "bb", "aaab", "aaabaaaa", "ababaaab", "é€é", "€a", "quick", "needle", "needle-9", "aaaaaaaab",
            "a needle longer than the block",
        ];
        for fill in fills {
            let text = fill.repeat(1200 / fill.len());
            for len in [16, 33, 34, 40, 47, 48, 49, 64, 65, 127, 255, 511, 512, 513, 1100] {
                let mut end = len.min(text.len());
                while !text.is_char_boundary(end) {
                    end -= 1;
                }
                let base = &text[..end];
                for needle in needles {
                    assert_eq!(find_bytes(base, needle), base.find(needle), "{base:?} {needle:?}");
                    for at in [0, 1, 15, 16, 31, 32, end / 2, end.saturating_sub(needle.len()), end] {
                        let mut at = at.min(end);
                        while !base.is_char_boundary(at) {
                            at -= 1;
                        }
                        let planted = format!("{}{needle}{}", &base[..at], &base[at..]);
                        assert_eq!(find_bytes(&planted, needle), planted.find(needle), "{planted:?} {needle:?}");
                    }
                }
            }
        }
    }
}

#[cfg(test)]
mod trim_tests {
    #[test]
    fn trim_text_agrees_with_str_trim() {
        let pieces = ["", " ", "\t", "\r\n", "\u{b}", "\u{c}", "\u{85}", "\u{a0}", "\u{3000}", "a", "é", "a b", "\u{1c}", "\0"];
        for a in pieces {
            for b in pieces {
                for c in pieces {
                    let text = format!("{a}{b}{c}");
                    assert_eq!(super::trim_text(&text), text.trim(), "{text:?}");
                }
            }
        }
    }
}

#[cfg(all(test, feature = "mimalloc-allocator", not(feature = "leak-count")))]
mod inline_append_room_tests {
    /// The room generated code assumes a string of `asked` bytes has (`compile_inline_append`).
    fn class_room(asked: usize) -> usize {
        let words = asked.div_ceil(8);
        let shift = if words <= 8 { 0 } else { (words - 1).ilog2() - 2 };
        ((((words - 1) >> shift) + 1) << shift) * 8
    }

    #[test]
    fn test_every_allocation_has_at_least_the_room_of_its_class() {
        extern "C" {
            fn mi_malloc_aligned(size: usize, align: usize) -> *mut std::ffi::c_void;
            fn mi_realloc_aligned(p: *mut std::ffi::c_void, size: usize, align: usize) -> *mut std::ffi::c_void;
            fn mi_usable_size(p: *const std::ffi::c_void) -> usize;
            fn mi_free(p: *mut std::ffi::c_void);
        }
        for asked in 16..=512 * 1024 {
            unsafe {
                let fresh = mi_malloc_aligned(asked, 8);
                assert!(mi_usable_size(fresh) >= class_room(asked), "{asked}");
                // A block shrunk or grown in place keeps the property for its new size.
                let moved = mi_realloc_aligned(fresh, asked - asked / 3, 8);
                assert!(mi_usable_size(moved) >= class_room(asked - asked / 3), "shrunk from {asked}");
                mi_free(moved);
            }
        }
    }
}

#[cfg(test)]
mod json_quote_tests {
    use super::{push_json_escaped, SHORT_STRING};

    fn quoted(text: &str) -> String {
        let mut out = String::from("\"");
        for c in text.chars() {
            match c {
                '"' => out.push_str("\\\""),
                '\\' => out.push_str("\\\\"),
                '\n' => out.push_str("\\n"),
                '\r' => out.push_str("\\r"),
                '\t' => out.push_str("\\t"),
                c if (c as u32) < 0x20 => out.push_str(&format!("\\u{:04x}", c as u32)),
                c => out.push(c),
            }
        }
        out.push('"');
        out
    }

    #[test]
    fn writes_a_plain_key_of_any_length() {
        for len in 0..=SHORT_STRING * 3 {
            let name: String = "abcdefghijklmnopqrstuvwxyz".chars().cycle().take(len).collect();
            for first in [true, false] {
                let mut out = String::from("{");
                super::push_json_plain_key(&mut out, &name, first);
                let comma = if first { "" } else { "," };
                assert_eq!(out, format!("{{{comma}\"{name}\":"));
            }
        }
    }

    /// Every ASCII byte and characters of each width, at every offset of texts either side of the short
    /// path, of one block and of two, with a second byte to escape further on.
    #[test]
    fn agrees_with_escaping_byte_by_byte() {
        let specials: Vec<String> = (0u8..0x80)
            .map(|b| char::from(b).to_string())
            .chain(["é", "日", "😀", "\u{80}", "\u{2028}", "\u{fffd}", "\u{d7ff}", "\u{e000}"].map(String::from))
            .collect();
        let mut out = String::from("before");
        for len in 0..=SHORT_STRING * 3 + 3 {
            for at in 0..len.max(1) {
                for special in &specials {
                    let mut text: String = "a".repeat(len);
                    if len > 0 {
                        text.replace_range(at..at + 1, special);
                    }
                    for second in [false, true] {
                        if second {
                            if at + 17 >= len {
                                continue;
                            }
                            text.push('\n');
                        }
                        out.truncate(6);
                        push_json_escaped(&mut out, &text);
                        assert_eq!(&out[6..], quoted(&text), "{text:?}");
                    }
                }
            }
        }
    }
}

#[cfg(test)]
mod csv_intern_tests {
    use super::*;

    /// Fields of 0 to 9 bytes, among them ones differing only in one byte or in trailing NULs.
    fn fields() -> Vec<Vec<u8>> {
        let mut all = vec![Vec::new()];
        for n in 1..=9 {
            all.push(vec![0; n]);
            all.push((1..=n as u8).collect());
            for at in 0..n {
                let mut field: Vec<u8> = (1..=n as u8).collect();
                field[at] = 0xff;
                all.push(field);
                let mut field = vec![0; n];
                field[at] = 1;
                all.push(field);
            }
        }
        all.sort();
        all.dedup();
        all
    }

    #[test]
    fn a_full_table_takes_no_more() {
        let mut table = CsvInternTable::default();
        unsafe {
            let first = intern_csv_field_in(&mut table, b"0");
            for i in 1..TABLE_LIMIT {
                intern_csv_field_in(&mut table, i.to_string().as_bytes());
            }
            for field in [&b"new"[..], b"a long new field"] {
                let before = table.misses;
                let string = intern_csv_field_in(&mut table, field);
                assert!(table.misses == before + 1 && holds_csv_field(string, field) && (*string).refcount == 1);
                lin_string_release(string);
            }
            assert_eq!(table.len(), TABLE_LIMIT);
            let before = table.misses;
            assert_eq!(intern_csv_field_in(&mut table, b"0"), first);
            assert_eq!(table.misses, before);
        }
    }

    #[test]
    fn equal_fields_and_only_those_share_a_string() {
        let fields = fields();
        let mut table = CsvInternTable::default();
        unsafe {
            let mut seen = Vec::new();
            for field in &fields {
                let boxed = field.clone().into_boxed_slice();
                seen.push(intern_csv_field_in(&mut table, &boxed));
            }
            for (field, &s) in fields.iter().zip(&seen) {
                let again = field.clone().into_boxed_slice();
                assert_eq!(s, intern_csv_field_in(&mut table, &again));
                for other in &fields {
                    assert_eq!(holds_csv_field(s, other), other == field, "{field:?} {other:?}");
                }
            }
            seen.sort();
            seen.dedup();
            assert_eq!(seen.len(), fields.len());
        }
    }
}

#[cfg(test)]
mod unchanged_tests {
    use super::*;

    unsafe fn made(text: &str) -> *mut LinString {
        lin_string_from_bytes(text.as_ptr(), text.len())
    }

    /// Each transform of `s` that leaves it as it is.
    unsafe fn same(s: *const LinString, absent: *const LinString, empty: *const LinString) -> [*mut LinString; 8] {
        [
            lin_string_trim(s),
            lin_string_trim_start(s),
            lin_string_trim_end(s),
            lin_string_replace(s, absent, empty),
            lin_string_replace_all(s, absent, empty),
            lin_string_replace_all(s, empty, absent),
            lin_string_to_lower(s),
            lin_string_replace(s, absent, absent),
        ]
    }

    #[test]
    fn an_unchanged_string_is_shared_and_outlives_its_source() {
        unsafe {
            for text in ["plain text", "a longer line of text that is searched with a searcher, not in place, é"] {
                let (s, absent, empty) = (made(text), made("#"), made(""));
                let results = same(s, absent, empty);
                assert!(results.iter().all(|&r| r == s));
                assert_eq!((*s).refcount, 1 + results.len() as u32);
                lin_string_release(s);
                for r in results {
                    assert_eq!((*r).as_str(), text);
                    lin_string_release(r);
                }
                lin_string_release(absent);
                lin_string_release(empty);
            }
        }
    }

    #[test]
    fn a_changed_string_is_a_new_one() {
        unsafe {
            let (s, a, empty) = (made(" Ab "), made("b"), made(""));
            for (r, expected) in [
                (lin_string_trim(s), "Ab"),
                (lin_string_trim_start(s), "Ab "),
                (lin_string_trim_end(s), " Ab"),
                (lin_string_replace_all(s, a, empty), " A "),
                (lin_string_replace(s, empty, a), "b bAbbb b"),
                (lin_string_to_upper(s), " AB "),
                (lin_string_to_lower(s), " ab "),
            ] {
                assert!(r != s);
                assert_eq!((*r).as_str(), expected);
                lin_string_release(r);
            }
            assert_eq!((*s).refcount, 1);
            for r in [s, a, empty] {
                lin_string_release(r);
            }
        }
    }

    #[test]
    fn a_literal_keeps_its_count() {
        unsafe {
            let (s, absent, empty) = (made("kept"), made("#"), made(""));
            (*s).refcount = IMMORTAL_RC;
            for r in same(s, absent, empty) {
                assert_eq!((*r).refcount, IMMORTAL_RC);
                lin_string_release(r);
            }
            assert_eq!((*s).refcount, IMMORTAL_RC);
            (*s).refcount = 1;
            for r in [s, absent, empty] {
                lin_string_release(r);
            }
        }
    }

    #[cfg(feature = "shared-rc")]
    #[test]
    fn threads_share_an_unchanged_string() {
        unsafe {
            let (s, absent, empty) = (made("shared by every thread"), made("#"), made(""));
            for r in [s, absent, empty] {
                (*r).refcount = SHARED_FLAG | 1;
            }
            let addresses = [s as usize, absent as usize, empty as usize];
            let threads: Vec<_> = (0..4)
                .map(|_| {
                    std::thread::spawn(move || {
                        let [s, absent, empty] = addresses.map(|a| a as *mut LinString);
                        for _ in 0..1000 {
                            for r in same(s, absent, empty) {
                                assert_eq!((*r).as_str(), "shared by every thread");
                                lin_string_release(r);
                            }
                        }
                    })
                })
                .collect();
            threads.into_iter().for_each(|t| t.join().unwrap());
            for r in [s, absent, empty] {
                assert_eq!(rc_peek(r as *const u32), SHARED_FLAG | 1);
                (*r).refcount = 1;
                lin_string_release(r);
            }
        }
    }
}

#[cfg(all(test, unix))]
mod copy_piece_tests {
    use super::copy_piece;

    // The source ends where an unreadable page begins, so a read past it stops the test.
    #[test]
    fn copies_every_length_without_reading_past_it() {
        unsafe {
            let page = libc::sysconf(libc::_SC_PAGESIZE) as usize;
            let map = libc::mmap(std::ptr::null_mut(), 2 * page, libc::PROT_READ | libc::PROT_WRITE, libc::MAP_PRIVATE | libc::MAP_ANONYMOUS, -1, 0);
            assert_ne!(map, libc::MAP_FAILED);
            let end = map.cast::<u8>().add(page);
            assert_eq!(libc::mprotect(end.cast(), page, libc::PROT_NONE), 0);
            for len in 0..40usize {
                let src = end.sub(len);
                for i in 0..len {
                    *src.add(i) = i as u8 + 1;
                }
                let mut dst = vec![0xEEu8; len + 8];
                copy_piece(src, dst.as_mut_ptr(), len);
                assert_eq!(&dst[..len], std::slice::from_raw_parts(src, len));
                assert!(dst[len..].iter().all(|&b| b == 0xEE), "wrote past {len}");
            }
            libc::munmap(map, 2 * page);
        }
    }
}

#[cfg(test)]
mod length_limit_tests {
    use super::*;

    #[test]
    fn a_string_holds_up_to_u32_max_bytes() {
        assert_eq!(string_len(0), Some(0));
        assert_eq!(string_len(3 << 30), Some(3 << 30));
        assert_eq!(string_len(u32::MAX as usize), Some(u32::MAX));
        assert_eq!(string_len(u32::MAX as usize + 1), None);
        assert_eq!(string_len((4 << 30) + 10), None);
    }
}

#[cfg(test)]
mod case_tests {
    use super::*;

    #[test]
    fn a_byte_is_found_wherever_it_lies_in_its_block() {
        for len in 0..100 {
            let mut bytes = vec![b'a'; len];
            assert!(!any_byte(&bytes, u8::is_ascii_uppercase), "{len}");
            for at in 0..len {
                bytes[at] = b'A';
                assert!(any_byte(&bytes, u8::is_ascii_uppercase), "{len} {at}");
                bytes[at] = b'a';
            }
        }
    }

    #[test]
    fn case_changes_agree_with_str_around_block_edges() {
        let pieces = ["a", "Z", "@", "[", "`", "{", "7", "é", "É", "ß", "ẞ", "İ", "ı", "Σ", "e\u{301}", "E\u{301}", "\u{301}"];
        for filler in ["a", "A", "-"] {
            for len in [0, 1, 4, 14, 15, 16, 30, 31, 32, 33, 63, 64, 65, 200] {
                for piece in pieces {
                    for at in [0, 1, 15, 16, 31, 32, 63, len / 2, len] {
                        let at = at.min(len);
                        let text = format!("{}{piece}{}", filler.repeat(at), filler.repeat(len - at));
                        unsafe {
                            let s = lin_string_from_bytes(text.as_ptr(), text.len());
                            for (got, want) in [(lin_string_to_lower(s), text.to_lowercase()), (lin_string_to_upper(s), text.to_uppercase())] {
                                assert_eq!((*got).as_str(), want, "{text:?}");
                                assert_eq!(got == s, want == text, "{text:?}");
                                lin_string_release(got);
                            }
                            lin_string_release(s);
                        }
                    }
                }
            }
        }
    }
}
