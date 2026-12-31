// SPDX-License-Identifier: GPL-3.0-or-later
//! Percent encoding, as the daemon writes it.

use crate::cstr::until_nul;

/// `url_encode()`: letters, digits and `-_.~` stay, a space becomes `+`, other bytes `%xx` in lower case.
fn encode(text: impl AsRef<[u8]>) -> Vec<u8> {
    let text = until_nul(text.as_ref());
    let mut out = Vec::with_capacity(text.len());
    for &c in text {
        if c.is_ascii_alphanumeric() || b"-_.~".contains(&c) {
            out.push(c);
        } else if c == b' ' {
            out.push(b'+');
        } else {
            const HEX: &[u8; 16] = b"0123456789abcdef";
            out.extend_from_slice(&[b'%', HEX[usize::from(c >> 4)], HEX[usize::from(c & 0xf)]]);
        }
    }
    out
}

/// `buffer_key_value_urlencode()`: `key=` and the encoded value.
pub fn key_value_into(out: &mut Vec<u8>, key: &str, value: impl AsRef<[u8]>) {
    out.extend_from_slice(key.as_bytes());
    out.push(b'=');
    out.extend_from_slice(&encode(value));
}

#[cfg(test)]
mod tests;
