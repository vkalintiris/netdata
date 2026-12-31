// SPDX-License-Identifier: GPL-3.0-or-later

/// Numbers in the bytes of a segment, as this machine keeps them. What is beyond the end is zero.
#[derive(Clone, Copy)]
pub struct Bytes<'a>(pub &'a [u8]);

impl<'a> Bytes<'a> {
    /// The bytes from `at` on.
    pub fn from(self, at: usize) -> Self {
        Self(self.0.get(at..).unwrap_or_default())
    }
    pub fn array<const N: usize>(self, at: usize) -> [u8; N] {
        self.from(at).0.first_chunk().copied().unwrap_or([0; N])
    }
    pub fn u8(self, at: usize) -> u8 {
        u8::from_ne_bytes(self.array(at))
    }
    pub fn u16(self, at: usize) -> u16 {
        u16::from_ne_bytes(self.array(at))
    }
    pub fn u32(self, at: usize) -> u32 {
        u32::from_ne_bytes(self.array(at))
    }
    pub fn u64(self, at: usize) -> u64 {
        u64::from_ne_bytes(self.array(at))
    }
    pub fn i64(self, at: usize) -> i64 {
        i64::from_ne_bytes(self.array(at))
    }
}
