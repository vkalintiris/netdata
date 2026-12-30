// SPDX-License-Identifier: GPL-3.0-or-later
//! Percent encoding, as the daemon writes and accepts it.

use crate::cstr::{at, until_nul};
use crate::number::hex_value;

/// `url_encode()`: letters, digits and `-_.~` stay, a space becomes `+`, other bytes `%xx` in lower case.
pub(crate) fn encode(text: impl AsRef<[u8]>) -> Vec<u8> {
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

/// The byte of a `%XX` at `i`, or zero.
fn escaped(s: &[u8], i: usize) -> u8 {
    match (at(s, i), hex_value(at(s, i + 1)), hex_value(at(s, i + 2))) {
        (b'%', Some(h), Some(l)) => h << 4 | l,
        _ => 0,
    }
}

/// `url_decode_r()` into a buffer of `size` bytes: the result has at most `size - 1`, and the rest of a longer URL
/// is dropped. `+` is a space. `None` for a broken escape, an escaped control character, escaped bytes that are not
/// one whole UTF-8 character, or a result that is not valid UTF-8 (U+FFFE and U+FFFF are not valid either).
pub fn decode(url: impl AsRef<[u8]>, size: usize) -> Option<String> {
    let url = until_nul(url.as_ref());
    let end = size.checked_sub(1)?;
    let mut out = Vec::with_capacity(url.len().min(end));
    let mut s = 0;

    while s < url.len() && out.len() < end {
        match url[s] {
            b'%' => {
                let first = escaped(url, s);
                if first >= 0x80 {
                    // the whole character must be escaped, and must fit with a byte to spare
                    let length = first.leading_ones() as usize;
                    if !(2..=4).contains(&length) || out.len() + length >= end {
                        return None;
                    }
                    for i in 0..length {
                        let c = escaped(url, s + i * 3);
                        if c < 0x80 || (i != 0 && c >= 0xc0) {
                            return None;
                        }
                        out.push(c);
                    }
                    s += length * 3;
                } else if (0x20..0x7f).contains(&first) {
                    out.push(first);
                    s += 3;
                } else {
                    // includes control characters, which could inject HTTP headers
                    return None;
                }
            }
            b'+' => {
                out.push(b' ');
                s += 1;
            }
            c => {
                out.push(c);
                s += 1;
            }
        }
    }

    String::from_utf8(out)
        .ok()
        .filter(|t| !t.contains(['\u{fffe}', '\u{ffff}']))
}

#[cfg(test)]
mod tests;
