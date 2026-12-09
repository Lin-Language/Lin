/// The 64-bit hash word cached in a `LinString` header and baked into string literals.
///
/// FNV-1a over the bytes, never zero (0 means "not computed" in the header). The runtime
/// (`lin-runtime`) and the compile-time literal emitter (`lin-codegen`) must agree on this
/// value bit for bit, so both call this one definition.
#[inline]
pub fn hash_word(bytes: &[u8]) -> u64 {
    let mut h: u64 = 0xcbf29ce484222325;
    for &b in bytes {
        h ^= b as u64;
        h = h.wrapping_mul(0x100000001b3);
    }
    if h == 0 { 1 } else { h }
}

#[cfg(test)]
mod tests {
    use super::hash_word;

    #[test]
    fn known_vectors() {
        assert_eq!(hash_word(b""), 0xcbf29ce484222325);
        assert_eq!(hash_word(b"a"), 0xaf63dc4c8601ec8c);
        assert_eq!(hash_word(b"foobar"), 0x85944171f73967e8);
    }
}
