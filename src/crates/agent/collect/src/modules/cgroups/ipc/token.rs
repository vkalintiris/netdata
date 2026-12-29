// SPDX-License-Identifier: GPL-3.0-or-later
//! The token that clients show: XXH3-64 of the 16 bytes of the invocation id, as `netipc_auth_token` of the C daemon.

/// The part of the secret of XXH3 that hashes 9 to 16 bytes.
const SECRET: [u64; 4] = [
    0x1f67_b3b7_a4a4_4072,
    0x78e5_c0cc_4ee6_79cb,
    0x2172_ffcc_7dd0_5a82,
    0x8e24_43f7_7446_08b8,
];

/// XXH3-64 without a seed, for exactly 16 bytes.
fn xxh3_64(input: &[u8; 16]) -> u64 {
    let value = u128::from_le_bytes(*input);
    let low = (value as u64) ^ (SECRET[0] ^ SECRET[1]);
    let high = ((value >> 64) as u64) ^ (SECRET[2] ^ SECRET[3]);
    let product = u128::from(low) * u128::from(high);
    let folded = (product as u64) ^ ((product >> 64) as u64);
    let mut hash = 16u64
        .wrapping_add(low.swap_bytes())
        .wrapping_add(high)
        .wrapping_add(folded);
    hash ^= hash >> 37;
    hash = hash.wrapping_mul(0x1656_6791_9E37_79F9);
    hash ^ (hash >> 32)
}

/// The token of an invocation id: 32 digits of a UUID, with or without dashes.
pub(super) fn of_invocation(invocation: &str) -> Option<u64> {
    let dashed = invocation.len() == 36
        && invocation
            .bytes()
            .enumerate()
            .all(|(at, byte)| (byte == b'-') == matches!(at, 8 | 13 | 18 | 23));
    if !dashed && invocation.len() != 32 {
        return None;
    }
    let digits: Vec<u32> = invocation
        .chars()
        .filter(|c| *c != '-')
        .map(|c| c.to_digit(16))
        .collect::<Option<_>>()?;
    let mut bytes = [0u8; 16];
    for (byte, pair) in bytes.iter_mut().zip(digits.as_chunks::<2>().0) {
        *byte = pair.iter().fold(0, |byte, digit| byte << 4 | *digit as u8);
    }
    (digits.len() == 32).then(|| xxh3_64(&bytes))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The values are those of `XXH3_64bits` of the C library.
    #[test]
    fn the_token_is_that_of_c() {
        let of = |id: &str| of_invocation(id);
        assert_eq!(of(&"0".repeat(32)), Some(15034821391391295848));
        assert_eq!(
            of("0123456789abcdef0123456789abcdef"),
            Some(2806489347123921551)
        );
        assert_eq!(
            of("01234567-89AB-CDEF-0123-456789abcdef"),
            Some(2806489347123921551)
        );
        assert_eq!(
            of("fffefdfc-fbfa-f9f8-8040-201008040201"),
            Some(5531136924804939837)
        );
        for bad in [
            "",
            "0123",
            &"g".repeat(32),
            &"-".repeat(36),
            &"0".repeat(33),
        ] {
            assert_eq!(of(bad), None, "{bad}");
        }
    }
}
