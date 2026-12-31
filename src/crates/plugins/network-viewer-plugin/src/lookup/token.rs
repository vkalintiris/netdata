// SPDX-License-Identifier: GPL-3.0-or-later
//! The number by which processes of the same agent know each other.

use twox_hash::XxHash3_64;

/// Of the id of the start of the agent: 32 hexadecimal digits, with or without the dashes of a UUID.
pub(super) fn of_invocation(id: &str) -> Option<u64> {
    let digits: String = id.chars().filter(|c| *c != '-').collect();
    if digits.len() != 32 {
        return None;
    }
    let id = u128::from_str_radix(&digits, 16).ok()?;
    Some(XxHash3_64::oneshot(&id.to_be_bytes()))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// All plugins and the daemon must come to the same number.
    #[test]
    fn the_token_is_the_hash_of_the_bytes() {
        assert_eq!(
            of_invocation(&"0".repeat(32)),
            Some(15_034_821_391_391_295_848)
        );
        let expected = Some(2_806_489_347_123_921_551);
        assert_eq!(of_invocation("0123456789abcdef0123456789abcdef"), expected);
        assert_eq!(
            of_invocation("01234567-89ab-cdef-0123-456789abcdef"),
            expected
        );
        assert_eq!(of_invocation("0123"), None);
        assert_eq!(of_invocation(&"g".repeat(32)), None);
    }
}
