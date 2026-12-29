// SPDX-License-Identifier: GPL-3.0-or-later
//! Numbers as they travel: decimal, `0x` hex, `#` base64 integers, and `%` hex or `@` base64 IEEE 754 doubles.
//!
//! The reading and writing is that of [`nd_text::number`], under the names of this protocol.

pub use nd_text::number::{
    NumberEncoding as Encoding, print_f64_encoded as push_f64, print_i64_encoded as push_i64,
    print_u64_encoded as push_u64, str2i as decimal_i32, str2l as decimal_i64,
    str2ll_encoded as i64_encoded, str2ndd_encoded as f64_prefix, str2u as decimal_u32,
    str2ul as decimal_u64, str2ull_encoded as u64_encoded,
};

/// A number as it arrived, decoded only when asked, so that it can be forwarded without being re-encoded.
#[derive(Clone, Copy, PartialEq, Eq, Default)]
pub struct Encoded<'a>(pub &'a [u8]);

impl<'a> Encoded<'a> {
    /// The bytes on the wire.
    pub fn raw(self) -> &'a [u8] {
        self.0
    }
    #[inline]
    pub fn as_u64(self) -> u64 {
        u64_encoded(self.0)
    }
    #[inline]
    pub fn as_i64(self) -> i64 {
        i64_encoded(self.0)
    }
    /// Seconds since the epoch: C casts the unsigned value to `time_t`.
    #[inline]
    pub fn as_time(self) -> i64 {
        u64_encoded(self.0) as i64
    }
    #[inline]
    pub fn as_f64(self) -> f64 {
        f64_prefix(self.0).0
    }
}

impl std::fmt::Debug for Encoded<'_> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "Encoded({:?})", String::from_utf8_lossy(self.0))
    }
}
