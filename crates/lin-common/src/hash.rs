/// Bit position of the two-bit ASCII state inside a string hash word.
///
/// Bits 55-56 are used by neither the slot index (low bits, masked by the table capacity) nor
/// the control byte (`hash >> 57`), so the state travels with the word without disturbing the
/// map probes in the runtime or in compiled code.
pub const ASCII_STATE_SHIFT: u32 = 55;
/// The string is all ASCII: codepoint index == byte index.
pub const ASCII_STATE_ASCII: u64 = 1;
/// The string contains at least one non-ASCII byte.
pub const ASCII_STATE_NON_ASCII: u64 = 2;

/// The 64-bit hash word cached in a `LinString` header and baked into string literals.
///
/// FNV-1a over the bytes with a two-bit ASCII state folded into bits 55-56. The state is a pure
/// function of the bytes, so equal strings still have equal words, and since it is never `00`
/// the word is never zero (0 means "not computed" in the header). The runtime (`lin-runtime`)
/// and the compile-time literal emitter (`lin-codegen`) must agree on this value bit for bit,
/// so both call this one definition.
#[inline]
pub fn hash_word(bytes: &[u8]) -> u64 {
    let mut h: u64 = 0xcbf29ce484222325;
    for &b in bytes {
        h ^= b as u64;
        h = h.wrapping_mul(0x100000001b3);
    }
    let state = if bytes.is_ascii() { ASCII_STATE_ASCII } else { ASCII_STATE_NON_ASCII };
    (h & !(3 << ASCII_STATE_SHIFT)) | (state << ASCII_STATE_SHIFT)
}

/// The ASCII state of a hash word: `ASCII_STATE_ASCII`, `ASCII_STATE_NON_ASCII`, or 0 when the
/// word has not been computed.
#[inline]
pub fn ascii_state(word: u64) -> u64 {
    (word >> ASCII_STATE_SHIFT) & 3
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn state_bits_follow_the_bytes() {
        assert_eq!(ascii_state(hash_word(b"")), ASCII_STATE_ASCII);
        assert_eq!(ascii_state(hash_word(b"hello")), ASCII_STATE_ASCII);
        assert_eq!(ascii_state(hash_word("h\u{e9}llo".as_bytes())), ASCII_STATE_NON_ASCII);
        assert_eq!(ascii_state(0), 0);
    }

    #[test]
    fn word_is_never_zero_and_equal_strings_agree() {
        for s in ["", "a", "foobar", "\u{1f600}"] {
            assert_ne!(hash_word(s.as_bytes()), 0);
            assert_eq!(hash_word(s.as_bytes()), hash_word(s.to_string().as_bytes()));
        }
    }

    #[test]
    fn fnv_core_is_preserved_outside_the_state_bits() {
        let mask = !(3u64 << ASCII_STATE_SHIFT);
        assert_eq!(hash_word(b"") & mask, 0xcbf29ce484222325 & mask);
        assert_eq!(hash_word(b"a") & mask, 0xaf63dc4c8601ec8c & mask);
        assert_eq!(hash_word(b"foobar") & mask, 0x85944171f73967e8 & mask);
    }
}
