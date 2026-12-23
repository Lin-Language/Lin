//! Where the fields of a packed record (and of a sum node's payload) live.
//!
//! Field order is no part of a record's type, so it is no part of the layout either: the slots are
//! placed by alignment, widest first, then by name. The order a record was written in is kept only by
//! its named descriptor, which printing, `keys` and JSON output follow.

/// The offset of each field, in the order given as `(name, slot size)`, and the total size padded to
/// 8 bytes. Alignment is the slot size capped at 8.
pub fn place_fields(header: u64, fields: &[(&str, u64)]) -> (Vec<u64>, u64) {
    let align = |i: usize| fields[i].1.clamp(1, 8);
    let mut order: Vec<usize> = (0..fields.len()).collect();
    // Shorter names first keeps the keys "0", "1", .. "10" in numeric order.
    order.sort_by_key(|&i| (std::cmp::Reverse(align(i)), fields[i].0.len(), fields[i].0));
    let mut offsets = vec![0; fields.len()];
    let mut offset = header;
    for i in order {
        offset = offset.div_ceil(align(i)) * align(i);
        offsets[i] = offset;
        offset += fields[i].1;
    }
    (offsets, offset.div_ceil(8) * 8)
}

#[cfg(test)]
mod tests {
    use super::place_fields;

    #[test]
    fn field_order_does_not_move_a_field() {
        let (a, total) = place_fields(24, &[("b", 1), ("x", 8), ("aa", 4), ("z", 4)]);
        let (b, other) = place_fields(24, &[("z", 4), ("aa", 4), ("x", 8), ("b", 1)]);
        assert_eq!(a, [40, 24, 36, 32]);
        assert_eq!(b, [32, 36, 24, 40]);
        assert_eq!((total, other), (48, 48));
    }
}
