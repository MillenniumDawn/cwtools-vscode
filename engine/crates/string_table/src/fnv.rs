//! Stable FNV-1a-64 hashing shared by cache keys and diagnostic digests.

/// FNV-1a offset basis, the conventional seed for a fresh hash.
pub const FNV_OFFSET: u64 = 0xcbf2_9ce4_8422_2325;

/// FNV-1a over `bytes`, continuing from `hash`. Unlike `DefaultHasher` it is
/// stable across toolchains, so persisted cache keys and diagnostic digests
/// survive restarts.
#[inline]
pub fn fnv1a(bytes: &[u8], mut hash: u64) -> u64 {
    const PRIME: u64 = 0x0000_0100_0000_01b3;
    for &b in bytes {
        hash ^= b as u64;
        hash = hash.wrapping_mul(PRIME);
    }
    hash
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn matches_standard_fnv1a_64_vectors() {
        assert_eq!(fnv1a(b"", FNV_OFFSET), 0xcbf2_9ce4_8422_2325);
        assert_eq!(fnv1a(b"a", FNV_OFFSET), 0xaf63_dc4c_8601_ec8c);
        assert_eq!(fnv1a(b"foobar", FNV_OFFSET), 0x8594_4171_f739_67e8);
    }

    #[test]
    fn continues_from_a_seed_across_split_input() {
        let whole = fnv1a(b"foobar", FNV_OFFSET);
        let split = fnv1a(b"bar", fnv1a(b"foo", FNV_OFFSET));
        assert_eq!(split, whole);
    }
}
