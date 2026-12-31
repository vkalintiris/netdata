// SPDX-License-Identifier: GPL-3.0-or-later

//! A name as it sits in the block, decoded only when it is asked for.

use std::fmt::{self, Write};

/// The name of an instance. It ends at its first zero character.
///
/// Names are UTF-16 as a rule. A provider may give single bytes in a code page of its own; those are read here as
/// Latin-1, which is exact for ASCII and keeps different names different.
#[derive(Clone, Copy)]
pub struct Name<'a> {
    bytes: &'a [u8],
    wide: bool,
}

impl<'a> Name<'a> {
    pub(crate) fn new(bytes: &'a [u8], code_page: u32) -> Self {
        Self {
            bytes,
            wide: code_page == 0,
        }
    }

    fn chars(&self) -> impl Iterator<Item = char> + 'a {
        let (wide, narrow): (&[u8], &[u8]) = if self.wide {
            (self.bytes, &[])
        } else {
            (&[], self.bytes)
        };
        let units = wide
            .as_chunks()
            .0
            .iter()
            .map(|&pair| u16::from_le_bytes(pair));
        char::decode_utf16(units)
            .map(|c| c.unwrap_or(char::REPLACEMENT_CHARACTER))
            .chain(narrow.iter().map(|&b| char::from(b)))
            .take_while(|&c| c != '\0')
    }

    pub fn is_empty(&self) -> bool {
        self.chars().next().is_none()
    }
}

impl fmt::Display for Name<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        self.chars().try_for_each(|c| f.write_char(c))
    }
}

impl fmt::Debug for Name<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "\"{self}\"")
    }
}

impl PartialEq<str> for Name<'_> {
    fn eq(&self, other: &str) -> bool {
        self.chars().eq(other.chars())
    }
}

impl PartialEq<&str> for Name<'_> {
    fn eq(&self, other: &&str) -> bool {
        *self == **other
    }
}
