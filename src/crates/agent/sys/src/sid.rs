// SPDX-License-Identifier: GPL-3.0-or-later
//! The ids by which Windows knows users and groups.

use std::fmt;

/// An id of a user, a group or a service, as `S-1-5-18`.
#[derive(Clone, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct Sid(Box<[u8]>);

/// The revision, the count of numbers, and six bytes that say who gave the id.
const HEAD: usize = 8;

impl Sid {
    /// The id at the start of the bytes, as it lies in the structures of Windows. `None` when it is none.
    pub fn from_bytes(bytes: &[u8]) -> Option<Self> {
        let (revision, count) = (*bytes.first()?, *bytes.get(1)?);
        let length = HEAD + usize::from(count) * 4;
        // as `IsValidSid` has it
        (revision == 1 && count <= 15)
            .then(|| bytes.get(..length))?
            .map(|bytes| Self(bytes.into()))
    }

    /// The bytes as Windows takes them.
    pub fn as_bytes(&self) -> &[u8] {
        &self.0
    }
}

impl fmt::Display for Sid {
    /// As `ConvertSidToStringSid` writes it.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let (head, numbers) = self.0.split_at_checked(HEAD).unwrap_or_default();
        let authority = head.iter().skip(2);
        let authority = authority.fold(0u64, |sum, byte| sum << 8 | u64::from(*byte));
        if u32::try_from(authority).is_ok() {
            write!(f, "S-1-{authority}")?;
        } else {
            write!(f, "S-1-0x{authority:012X}")?;
        }
        for number in numbers.as_chunks().0 {
            write!(f, "-{}", u32::from_le_bytes(*number))?;
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_sid_is_cut_out_and_written() {
        let text = |bytes: &[u8]| Sid::from_bytes(bytes).map(|sid| sid.to_string());
        let system = [1, 1, 0, 0, 0, 0, 0, 5, 18, 0, 0, 0];
        assert_eq!(text(&system).as_deref(), Some("S-1-5-18"));
        assert_eq!(text(&system[..11]), None);
        let behind = [&system[..], &[7, 7]].concat();
        assert_eq!(Sid::from_bytes(&behind).unwrap().as_bytes(), system);

        let administrators = [1, 2, 0, 0, 0, 0, 0, 5, 32, 0, 0, 0, 0x20, 2, 0, 0];
        assert_eq!(text(&administrators).as_deref(), Some("S-1-5-32-544"));
        let large = [1, 1, 0, 1, 0, 0, 0, 0xab, 0xff, 0xff, 0xff, 0xff];
        let expected = "S-1-0x0001000000AB-4294967295";
        assert_eq!(text(&large).as_deref(), Some(expected));
        assert_eq!(text(&[2, 0, 0, 0, 0, 0, 0, 5]), None);
        assert_eq!(text(&[]), None);
    }
}
