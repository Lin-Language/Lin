/// Bit position of the two-bit ASCII state inside a string hash word.
///
/// Bits 48-49 are used by neither the slot index (low bits, masked by the table capacity) nor
/// the control byte (`hash >> 57`), so the state travels with the word without disturbing the
/// map probes in the runtime or in compiled code. They are the low bits of one byte of the word,
/// so compiled code tests them with a byte load.
pub const ASCII_STATE_SHIFT: u32 = 48;
/// The string is all ASCII: codepoint index == byte index.
pub const ASCII_STATE_ASCII: u64 = 1;
/// The string contains at least one non-ASCII byte.
pub const ASCII_STATE_NON_ASCII: u64 = 2;

const K0: u64 = 0x9E37_79B9_7F4A_7C15;
const K1: u64 = 0xA076_1D64_78BD_642F;
const K2: u64 = 0xE703_7ED1_A0B4_28DB;
const HIGH_BITS: u64 = 0x8080_8080_8080_8080;

#[inline(always)]
fn mix(a: u64, b: u64) -> u64 {
    let m = (a as u128).wrapping_mul(b as u128);
    (m as u64) ^ ((m >> 64) as u64)
}

/// `bytes[at..at + 8]` as a little-endian word. Callers guarantee `at + 8 <= bytes.len()`.
#[inline(always)]
fn read8(bytes: &[u8], at: usize) -> u64 {
    debug_assert!(at + 8 <= bytes.len());
    // SAFETY: in range per the caller contract above.
    u64::from_le(unsafe { (bytes.as_ptr().add(at) as *const u64).read_unaligned() })
}

/// `bytes[at..at + 4]` as a little-endian word. Callers guarantee `at + 4 <= bytes.len()`.
#[inline(always)]
fn read4(bytes: &[u8], at: usize) -> u64 {
    debug_assert!(at + 4 <= bytes.len());
    // SAFETY: in range per the caller contract above.
    u32::from_le(unsafe { (bytes.as_ptr().add(at) as *const u32).read_unaligned() }) as u64
}

/// The 64-bit hash word cached in a `LinString` header and baked into string literals.
///
/// A word-at-a-time multiply-fold hash of the bytes (little-endian reads, so the value is the
/// same on every target) with a two-bit ASCII state folded into bits 48-49. The state is a pure
/// function of the bytes, so equal strings still have equal words, and since it is never `00`
/// the word is never zero (0 means "not computed" in the header). The low bits (slot index) and
/// the top seven bits (control byte) are both well mixed. The runtime (`lin-runtime`) and the
/// compile-time literal emitter (`lin-codegen`) must agree on this value bit for bit, so both
/// call this one definition.
#[inline]
pub fn hash_word(bytes: &[u8]) -> u64 {
    let len = bytes.len();
    let mut seed = K0 ^ (len as u64);
    let mut seen = 0u64;
    let (a, b);
    if len <= 16 {
        if len >= 8 {
            a = read8(bytes, 0);
            b = read8(bytes, len - 8);
            seen = a | b;
        } else if len >= 4 {
            a = read4(bytes, 0);
            b = read4(bytes, len - 4);
            seen = (a | b) * 0x0000_0001_0000_0001;
        } else if len > 0 {
            a = ((bytes[0] as u64) << 16) | ((bytes[len >> 1] as u64) << 8) | bytes[len - 1] as u64;
            b = 0;
            seen = a;
        } else {
            a = 0;
            b = 0;
        }
    } else {
        let mut i = 0;
        while len - i > 16 {
            let x = read8(bytes, i);
            let y = read8(bytes, i + 8);
            seen |= x | y;
            seed = mix(x ^ K1, y ^ seed);
            i += 16;
        }
        a = read8(bytes, len - 16);
        b = read8(bytes, len - 8);
        seen |= a | b;
    }
    let h = mix(K2 ^ (len as u64), mix(a ^ K1, b ^ seed));
    let state = if seen & HIGH_BITS == 0 { ASCII_STATE_ASCII } else { ASCII_STATE_NON_ASCII };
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
    fn ascii_state_is_exact_at_every_length() {
        for len in 0..70usize {
            for pos in 0..len {
                let mut v = vec![b'a'; len];
                assert_eq!(ascii_state(hash_word(&v)), ASCII_STATE_ASCII);
                v[pos] = 0x80;
                assert_eq!(ascii_state(hash_word(&v)), ASCII_STATE_NON_ASCII, "len {len} pos {pos}");
            }
        }
    }

    #[test]
    fn nearby_keys_spread_over_index_and_control_bits() {
        let mut idx = std::collections::HashSet::new();
        let mut ctl = std::collections::HashSet::new();
        for i in 0..4096u32 {
            let w = hash_word(format!("key-{i}").as_bytes());
            idx.insert(w & 0xfff);
            ctl.insert(w >> 57);
        }
        assert!(idx.len() > 2300, "index bits cluster: {}", idx.len());
        assert_eq!(ctl.len(), 128);
    }

    #[test]
    fn every_length_and_byte_changes_the_word() {
        let mut seen = std::collections::HashSet::new();
        for len in 0..40usize {
            let base = vec![b'x'; len];
            assert!(seen.insert(hash_word(&base)));
            for pos in 0..len {
                let mut v = base.clone();
                v[pos] = b'y';
                assert!(seen.insert(hash_word(&v)), "len {len} pos {pos}");
            }
        }
    }
}
