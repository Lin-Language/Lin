//! Ordering positions by sort keys held as one list per part: the key list of a `sortBy`, and the
//! fields a comparator over several keys reads.

use crate::tagged::{
    difference_keys, lin_tagged_sort_cmp, radix_sort, radix_sort_high_bits, sort_cmp_floats, sort_elem, TextKey,
    TaggedVal, RADIX_MIN_LEN, TAG_BOOL, TAG_FLOAT32, TAG_FLOAT64, TAG_INT16, TAG_INT32, TAG_INT64, TAG_INT8, TAG_STR,
    TAG_UINT16, TAG_UINT32, TAG_UINT64, TAG_UINT8,
};

/// One part of every element's sort key.
struct Column<'a> {
    parts: Parts<'a>,
    descending: bool,
}

enum Parts<'a> {
    Int32(&'a [i32]),
    Int64(&'a [i64]),
    UInt64(&'a [u64]),
    Int16(&'a [i16]),
    Int8(&'a [i8]),
    UInt32(&'a [u32]),
    UInt16(&'a [u16]),
    UInt8(&'a [u8]),
    Float64(&'a [f64]),
    Float32(&'a [f32]),
    Text(Vec<TextKey<'a>>),
    Tagged(Vec<TaggedVal>),
}

const SIGN: u64 = 1 << 63;

/// Heads are read this many at a time, so that the match on the element type is compiled once.
const HEADS: usize = 256;

impl<'a> Column<'a> {
    unsafe fn new(arr: *const crate::array::LinArray, n: usize, descending: bool) -> Self {
        unsafe fn flat<'a, T>(arr: *const crate::array::LinArray, n: usize) -> &'a [T] {
            std::slice::from_raw_parts((*arr).data as *const T, n)
        }
        let parts = match (*arr).elem_tag {
            _ if n == 0 => Parts::Int32(&[]),
            TAG_INT32 => Parts::Int32(flat(arr, n)),
            TAG_INT64 => Parts::Int64(flat(arr, n)),
            TAG_UINT64 => Parts::UInt64(flat(arr, n)),
            TAG_INT16 => Parts::Int16(flat(arr, n)),
            TAG_INT8 => Parts::Int8(flat(arr, n)),
            TAG_UINT32 => Parts::UInt32(flat(arr, n)),
            TAG_UINT16 => Parts::UInt16(flat(arr, n)),
            TAG_UINT8 => Parts::UInt8(flat(arr, n)),
            TAG_FLOAT64 => Parts::Float64(flat(arr, n)),
            TAG_FLOAT32 => Parts::Float32(flat(arr, n)),
            _ => {
                let views: Vec<TaggedVal> = (0..n).map(|i| sort_elem(arr, i)).collect();
                if views.iter().all(|v| v.tag == TAG_STR) {
                    let text = |v: &TaggedVal| TextKey::new(&*(v.payload as *const crate::string::LinString));
                    Parts::Text(views.iter().map(text).collect())
                } else {
                    Parts::Tagged(views)
                }
            }
        };
        Column { parts, descending }
    }

    /// Whether equal heads mean equal parts.
    fn exact(&self) -> bool {
        !matches!(self.parts, Parts::Text(_))
    }

    /// Whether each part has a head: a number that orders as the parts do.
    fn has_heads(&self) -> bool {
        match &self.parts {
            Parts::Tagged(k) => k.iter().all(|v| v.tag == TAG_BOOL),
            _ => true,
        }
    }

    /// The heads of the parts from `from`, as many as `out` holds. Only where `has_heads`.
    fn heads(&self, from: usize, out: &mut [u64]) {
        fn fill<T: Copy>(k: &[T], from: usize, out: &mut [u64], head: impl Fn(T) -> u64) {
            for (slot, &v) in out.iter_mut().zip(&k[from..]) {
                *slot = head(v);
            }
        }
        match &self.parts {
            Parts::Int32(k) => fill(k, from, out, |v| v as i64 as u64 ^ SIGN),
            Parts::Int64(k) => fill(k, from, out, |v| v as u64 ^ SIGN),
            Parts::UInt64(k) => fill(k, from, out, |v| v),
            Parts::Int16(k) => fill(k, from, out, |v| v as i64 as u64 ^ SIGN),
            Parts::Int8(k) => fill(k, from, out, |v| v as i64 as u64 ^ SIGN),
            Parts::UInt32(k) => fill(k, from, out, u64::from),
            Parts::UInt16(k) => fill(k, from, out, u64::from),
            Parts::UInt8(k) => fill(k, from, out, u64::from),
            Parts::Float64(k) => fill(k, from, out, float_head),
            Parts::Float32(k) => fill(k, from, out, |v| float_head(f64::from(v))),
            Parts::Text(k) => {
                for (slot, text) in out.iter_mut().zip(&k[from..]) {
                    *slot = text.head;
                }
            }
            Parts::Tagged(k) => {
                for (slot, v) in out.iter_mut().zip(&k[from..]) {
                    *slot = u64::from(v.payload & 0xFF != 0);
                }
            }
        }
    }

    /// Calls `each` with every position and its head.
    fn for_heads(&self, n: usize, mut each: impl FnMut(usize, u64)) {
        let mut chunk = [0u64; HEADS];
        for from in (0..n).step_by(HEADS) {
            let chunk = &mut chunk[..HEADS.min(n - from)];
            self.heads(from, chunk);
            for (i, &head) in chunk.iter().enumerate() {
                each(from + i, head);
            }
        }
    }

    /// The least and greatest head, `None` where the parts have no head.
    fn bounds(&self, n: usize) -> Option<(u64, u64)> {
        if n == 0 || !self.has_heads() {
            return None;
        }
        let (mut lo, mut hi) = (u64::MAX, 0);
        self.for_heads(n, |_, head| (lo, hi) = (lo.min(head), hi.max(head)));
        Some((lo, hi))
    }

    /// As `lin_tagged_sort_cmp` orders the two parts, the other way about when descending.
    #[inline(always)]
    fn cmp(&self, a: usize, b: usize) -> std::cmp::Ordering {
        let order = match &self.parts {
            Parts::Int32(k) => k[a].cmp(&k[b]),
            Parts::Int64(k) => k[a].cmp(&k[b]),
            Parts::UInt64(k) => k[a].cmp(&k[b]),
            Parts::Int16(k) => k[a].cmp(&k[b]),
            Parts::Int8(k) => k[a].cmp(&k[b]),
            Parts::UInt32(k) => k[a].cmp(&k[b]),
            Parts::UInt16(k) => k[a].cmp(&k[b]),
            Parts::UInt8(k) => k[a].cmp(&k[b]),
            Parts::Float64(k) => sort_cmp_floats(k[a], k[b]),
            Parts::Float32(k) => sort_cmp_floats(f64::from(k[a]), f64::from(k[b])),
            Parts::Text(k) => k[a].cmp(&k[b]),
            Parts::Tagged(k) => unsafe {
                lin_tagged_sort_cmp(
                    &k[a] as *const TaggedVal as *const u8,
                    &k[b] as *const TaggedVal as *const u8,
                )
                .cmp(&0)
            },
        };
        if self.descending {
            order.reverse()
        } else {
            order
        }
    }
}

/// A float's bits, ordered as `sort_cmp_floats` orders the floats.
pub(crate) fn float_head(v: f64) -> u64 {
    if v.is_nan() {
        return u64::MAX;
    }
    let bits = if v == 0.0 { 0 } else { v.to_bits() };
    if bits >> 63 == 0 {
        bits | 1 << 63
    } else {
        !bits
    }
}

/// How a column's heads go into a packed key: `(head ^ flip) - base`, `width` bits, at `shift`.
struct Field<'a, 'c> {
    column: &'c Column<'a>,
    base: u64,
    flip: u64,
    width: u32,
    shift: u32,
}

/// The leading columns that fit into a key of `room` bits, each in as few bits as its values span,
/// and the key's width. Every column must have a head and be exact.
fn layout<'a, 'c>(columns: &'c [Column<'a>], n: usize, room: u32) -> (Vec<Field<'a, 'c>>, u32) {
    let mut fields = Vec::new();
    let mut used = 0;
    for column in columns.iter().take_while(|c| c.exact()) {
        let Some((lo, hi)) = column.bounds(n) else { break };
        let width = u64::BITS - (hi - lo).leading_zeros();
        if used + width > room {
            break;
        }
        // `!head` reverses the order.
        let (base, flip) = if column.descending { (!hi, u64::MAX) } else { (lo, 0) };
        fields.push(Field { column, base, flip, width, shift: 0 });
        used += width;
    }
    let mut below = used;
    for field in &mut fields {
        below -= field.width;
        field.shift = below;
    }
    (fields, used)
}

/// ORs each field of each element into `keys`, `put` taking a field's value to its place.
fn pack<T>(keys: &mut [T], fields: &[Field], put: impl Fn(&mut T, u64, u32)) {
    for field in fields {
        let Field { column, base, flip, shift, width } = *field;
        if width == 0 {
            continue;
        }
        column.for_heads(keys.len(), |i, head| put(&mut keys[i], (head ^ flip) - base, shift));
    }
}

/// The positions of `words`, each `(key << index_bits) | position` with `key_bits` of key, in order
/// of key and then position.
fn order_words(mut words: Vec<u64>, index_bits: u32, key_bits: u32) -> Vec<u32> {
    let mask = (1u64 << index_bits) - 1;
    if !words.is_sorted() {
        // Keys strictly the other way about: no ties to keep in order.
        if words.windows(2).all(|w| w[0] >> index_bits > w[1] >> index_bits) {
            words.reverse();
        } else if words.len() < RADIX_MIN_LEN {
            words.sort_unstable();
        } else {
            radix_sort_high_bits(&mut words, index_bits, key_bits);
        }
    }
    words.into_iter().map(|w| (w & mask) as u32).collect()
}

/// [`order_columns`] where every column is exact and the values fit one or two words, `None` otherwise.
fn order_packed(columns: &[Column], n: usize) -> Option<Vec<u32>> {
    if n < 2 || !columns.iter().all(Column::exact) {
        return None;
    }
    let (fields, bits) = layout(columns, n, u64::BITS);
    let index_bits = u64::BITS - (n as u64 - 1).leading_zeros();
    if fields.len() == columns.len() && bits + index_bits <= u64::BITS {
        let mut words: Vec<u64> = (0..n as u64).collect();
        pack(&mut words, &fields, |word, v, shift| *word |= v << (shift + index_bits));
        return Some(order_words(words, index_bits, bits));
    }
    if fields.len() == columns.len() {
        // One word, the position beside it.
        let mut keyed: Vec<(u64, u32)> = (0..n as u32).map(|i| (0, i)).collect();
        pack(&mut keyed, &fields, |k, v, shift| k.0 |= v << shift);
        return Some(order_keyed(keyed, |keyed| radix_sort(keyed, bits, |k, shift| k.0 >> shift)));
    }
    // Two words and the position. The first word holds the leading columns that fit it.
    let low = &columns[fields.len()..];
    let (low_fields, low_bits) = layout(low, n, u64::BITS);
    if low_fields.len() != low.len() {
        return None;
    }
    let mut keyed: Vec<([u64; 2], u32)> = (0..n as u32).map(|i| ([0; 2], i)).collect();
    pack(&mut keyed, &fields, |k, v, shift| k.0[0] |= v << shift);
    pack(&mut keyed, &low_fields, |k, v, shift| k.0[1] |= v << shift);
    Some(order_keyed(keyed, |keyed| {
        if low_bits > 0 {
            radix_sort(keyed, low_bits, |k, shift| k.0[1] >> shift);
        }
        radix_sort(keyed, bits, |k, shift| k.0[0] >> shift);
    }))
}

/// The positions of `keyed`, which is in position order, in order of key and then position; `radix`
/// is the stable sort by key.
fn order_keyed<K: Ord + Copy>(mut keyed: Vec<(K, u32)>, radix: impl FnOnce(&mut Vec<(K, u32)>)) -> Vec<u32> {
    if !keyed.is_sorted() {
        if keyed.windows(2).all(|w| w[0].0 > w[1].0) {
            keyed.reverse();
        } else if keyed.len() < RADIX_MIN_LEN {
            keyed.sort_unstable();
        } else {
            radix(&mut keyed);
        }
    }
    keyed.into_iter().map(|(_, i)| i).collect()
}

/// Fewer elements than this are not worth measuring the columns' value spans for.
const PACK_MIN_LEN: usize = 64;

/// The positions `0..n` in key order, ties by position, all of them or the first `part`. Each position
/// is sorted beside a number from its leading columns, which decides most comparisons.
unsafe fn order_columns(columns: &[Column], n: usize, part: usize) -> Vec<u32> {
    let small = n < PACK_MIN_LEN;
    if part >= n && !small {
        if let Some(order) = order_packed(columns, n) {
            return order;
        }
    }
    // The leading exact columns, then as much of the next column's head as there is room for.
    let (fields, used) = if small { (Vec::new(), 0) } else { layout(columns, n, u64::BITS) };
    let mut exact = fields.len();
    let mut heads = vec![0u64; n];
    if let Some(next) = columns.get(exact).filter(|c| used < u64::BITS && c.has_heads()) {
        let flip = if next.descending { u64::MAX } else { 0 };
        if used == 0 {
            next.heads(0, &mut heads);
            if next.descending {
                heads.iter_mut().for_each(|head| *head = !*head);
            }
            // A whole exact head leaves nothing to compare in its column.
            exact += usize::from(next.exact());
        } else {
            pack(&mut heads, &fields, |head, v, shift| *head |= v << (shift + u64::BITS - used));
            next.for_heads(n, |i, head| heads[i] |= (head ^ flip) >> used);
        }
    } else if used > 0 {
        pack(&mut heads, &fields, |head, v, shift| *head |= v << (shift + u64::BITS - used));
    }
    let rest = &columns[exact..];
    let cmp = |a: &(u64, u32), b: &(u64, u32)| {
        if a.0 != b.0 {
            return a.0.cmp(&b.0);
        }
        for column in rest {
            let order = column.cmp(a.1 as usize, b.1 as usize);
            if order.is_ne() {
                return order;
            }
        }
        std::cmp::Ordering::Equal
    };
    let mut keyed: Vec<(u64, u32)> = heads.into_iter().zip(0..n as u32).collect();
    if part < n {
        let total = |a: &(u64, u32), b: &(u64, u32)| cmp(a, b).then(a.1.cmp(&b.1));
        keyed.select_nth_unstable_by(part, total);
        keyed.truncate(part);
        keyed.sort_unstable_by(total);
    } else {
        keyed.sort_by(cmp);
    }
    keyed.into_iter().map(|(_, i)| i).collect()
}

/// A comparator sort by `count` keys, one list each, most significant first: writes into `order`, a
/// flat `Int32` list as long as they are, the positions in stable key order. Bit `i` of `descending`
/// reverses key `i`; bit `i` of `difference` says the comparator subtracts two of them. Returns 0 and
/// writes nothing where the keys do not give the comparator's order: a subtraction that wraps, or a
/// NaN, which is neither before nor after any number.
#[no_mangle]
pub unsafe extern "C-unwind" fn lin_order_by_keys(
    order: *mut crate::array::LinArray,
    k0: *const crate::array::LinArray,
    k1: *const crate::array::LinArray,
    k2: *const crate::array::LinArray,
    k3: *const crate::array::LinArray,
    count: i32,
    descending: i32,
    difference: i32,
) -> i32 {
    let n = (*order).len as usize;
    let keys = [k0, k1, k2, k3];
    for (i, &key) in keys.iter().take(count as usize).enumerate() {
        if difference & (1 << i) != 0 && difference_keys(key).is_none() {
            return 0;
        }
        let nan = match (*key).elem_tag {
            TAG_FLOAT64 => std::slice::from_raw_parts((*key).data as *const f64, n).iter().any(|v| v.is_nan()),
            TAG_FLOAT32 => std::slice::from_raw_parts((*key).data as *const f32, n).iter().any(|v| v.is_nan()),
            _ => false,
        };
        if nan {
            return 0;
        }
    }
    let columns: Vec<Column> = keys
        .iter()
        .take(count as usize)
        .enumerate()
        .map(|(i, &key)| Column::new(key, n, descending & (1 << i) != 0))
        .collect();
    let out = (*order).data as *mut i32;
    for (j, i) in order_columns(&columns, n, n).into_iter().enumerate() {
        *out.add(j) = i as i32;
    }
    1
}

/// `lin_sort_perm_first` of keys held as one list per part. `elements` is the length of the list being
/// sorted: a key function that removed elements leaves indexes that must still fault.
#[no_mangle]
pub unsafe extern "C-unwind" fn lin_sort_columns(
    columns: *const crate::array::LinArray,
    count: i32,
    elements: i32,
) -> *mut crate::array::LinArray {
    let parts: Vec<*const crate::array::LinArray> = (0..(*columns).len as usize)
        .map(|i| sort_elem(columns, i).payload as *const crate::array::LinArray)
        .collect();
    let n = parts.first().map_or(0, |&p| (*p).len as usize);
    if n > i32::MAX as usize {
        crate::fault::runtime_fault("sortBy: too many elements to sort");
    }
    let parts: Vec<Column> = parts.into_iter().map(|p| Column::new(p, n, false)).collect();
    let part = if count >= 0 && (count as usize) < n / 4 && (elements as usize) >= n { count as usize } else { n };
    // `sort_by` may panic on a comparator that is not a total order; a panic must not cross the C ABI.
    let order = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| order_columns(&parts, n, part)));
    let Ok(order) = order else { crate::fault::runtime_fault("sortBy: keys are not totally ordered") };
    let out = crate::array::lin_flat_array_alloc_i32(order.len() as u64);
    for i in order {
        crate::array::lin_flat_array_push_i32(out, i as i32);
    }
    out
}
