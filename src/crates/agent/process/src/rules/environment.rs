// SPDX-License-Identifier: GPL-3.0-or-later
//! The block of variables of a new process.

use std::collections::BTreeMap;

/// A name as Windows compares it: case does not count.
fn key(name: &[u16]) -> Vec<u16> {
    let mut key = Vec::with_capacity(name.len());
    for c in char::decode_utf16(name.iter().copied()) {
        match c {
            Ok(c) => {
                let mut upper = c.to_uppercase();
                // one that becomes several letters stays what it is for Windows
                let c = match (upper.next(), upper.next()) {
                    (Some(upper), None) => upper,
                    _ => c,
                };
                key.extend_from_slice(c.encode_utf16(&mut [0; 2]));
            }
            Err(half) => key.push(half.unpaired_surrogate()),
        }
    }
    key
}

/// The variables sorted by name, each one ended by a zero, and one more at the end. Of two with the same name the later one
/// counts. `None` when one has a zero in it.
pub(crate) fn block(variables: impl Iterator<Item = (Vec<u16>, Vec<u16>)>) -> Option<Vec<u16>> {
    let mut sorted = BTreeMap::new();
    for (name, value) in variables {
        if name.contains(&0) || value.contains(&0) {
            return None;
        }
        sorted.insert(key(&name), (name, value));
    }
    let mut block = Vec::new();
    for (name, value) in sorted.into_values() {
        block.extend(name);
        block.push(b'='.into());
        block.extend(value);
        block.push(0);
    }
    // an empty block has two as well
    if block.is_empty() {
        block.push(0);
    }
    block.push(0);
    Some(block)
}
