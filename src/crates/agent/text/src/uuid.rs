// SPDX-License-Identifier: GPL-3.0-or-later
//! UUIDs as text, and the UUIDs the daemon derives from content.

use crate::cstr::{at, until_nul};
use crate::number::hex_value;

/// A UUID in its byte order (`nd_uuid_t`).
pub type Uuid = [u8; 16];

pub const ZERO: Uuid = [0; 16];

/// `uuid_is_null()`.
pub fn is_null(uuid: &Uuid) -> bool {
    *uuid == ZERO
}

fn unparse(uuid: &Uuid, hex: &[u8; 16], hyphens: bool) -> String {
    let mut out = String::with_capacity(36);
    for (i, b) in uuid.iter().enumerate() {
        if hyphens && matches!(i, 4 | 6 | 8 | 10) {
            out.push('-');
        }
        out.push(char::from(hex[usize::from(b >> 4)]));
        out.push(char::from(hex[usize::from(b & 0xf)]));
    }
    out
}

/// 36 characters, lower case.
pub fn unparse_lower(uuid: &Uuid) -> String {
    unparse(uuid, b"0123456789abcdef", true)
}

/// 32 characters, lower case, no hyphens.
pub fn unparse_lower_compact(uuid: &Uuid) -> String {
    unparse(uuid, b"0123456789abcdef", false)
}

/// `uuid_parse_compact()`: exactly 32 hex digits.
pub fn parse_compact(text: impl AsRef<[u8]>) -> Option<Uuid> {
    let s = until_nul(text.as_ref());
    if s.len() != 32 {
        return None;
    }
    let mut uuid = ZERO;
    for (b, pair) in uuid.iter_mut().zip(s.as_chunks::<2>().0) {
        *b = hex_value(pair[0])? << 4 | hex_value(pair[1])?;
    }
    Some(uuid)
}

/// `uuid_parse()` / `uuid_parse_flexi()`: 32 hex digits with no hyphens or four, between any of the byte pairs.
/// Text after the last digit is ignored.
pub fn parse(text: impl AsRef<[u8]>) -> Option<Uuid> {
    let s = until_nul(text.as_ref());
    let mut uuid = ZERO;
    let mut i = 0;
    let mut hyphens = 0;
    for b in &mut uuid {
        if at(s, i) == b'-' {
            i += 1;
            hyphens += 1;
        }
        let high = hex_value(at(s, i))?;
        let low = hex_value(at(s, i + 1))?;
        *b = high << 4 | low;
        i += 2;
    }
    (hyphens == 0 || hyphens == 4).then_some(uuid)
}

/// `UUID_generate_from_hash()`: XXH3-128 of the payload, marked as a version 4 UUID.
pub fn from_hash(payload: &[u8]) -> Uuid {
    // the C struct holds the low half first, each in machine order
    let mut uuid = twox_hash::XxHash3_128::oneshot(payload).to_le_bytes();
    uuid[6] = uuid[6] & 0x0f | 0x40;
    uuid[8] = uuid[8] & 0x3f | 0x80;
    uuid
}

/// The number by which processes of one agent know each other, from `NETDATA_INVOCATION_ID`. `netipc_auth_token()` in C.
pub fn service_token(invocation: &str) -> Option<u64> {
    parse(invocation).map(|id| twox_hash::XxHash3_64::oneshot(&id))
}

#[cfg(test)]
mod tests;
