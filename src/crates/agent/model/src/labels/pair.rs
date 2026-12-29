// SPDX-License-Identifier: GPL-3.0-or-later
//! The `name=value` texts of configuration scripts (`rrdlabels_add_pair()`).

/// The name ends at the first `=` or `:` outside quotes; the value is the rest.
pub(super) fn split(text: &[u8]) -> (Vec<u8>, Vec<u8>) {
    let mut bytes = text.iter().copied().take_while(|&c| c != 0);
    let name = unquote(&mut bytes, b"=:");
    let value = unquote(&mut bytes, b"");
    (name, value)
}

/// Reads up to one of `ends`, which it consumes.
fn unquote(bytes: &mut impl Iterator<Item = u8>, ends: &[u8]) -> Vec<u8> {
    let mut out = Vec::new();
    let mut quote = None;
    while let Some(c) = bytes.next() {
        match quote {
            None if c == b'\'' || c == b'"' => quote = Some(c),
            None if ends.contains(&c) => break,
            Some(q) if c == q => quote = None,
            // At the very end the backslash stays.
            Some(_) if c == b'\\' => out.push(bytes.next().unwrap_or(c)),
            _ => out.push(c),
        }
    }
    out
}
