// SPDX-License-Identifier: GPL-3.0-or-later
//! Words of shell lines.

/// `text` as one word of a shell line.
pub(crate) fn quote(text: &[u8]) -> Vec<u8> {
    let plain = |c: &u8| c.is_ascii_alphanumeric() || b"/._-+:@%,=".contains(c);
    if !text.is_empty() && text.iter().all(plain) {
        return text.to_owned();
    }
    let mut out = vec![b'\''];
    for &c in text {
        if c == b'\'' {
            out.extend_from_slice(b"'\\''");
        } else {
            out.push(c);
        }
    }
    out.push(b'\'');
    out
}
