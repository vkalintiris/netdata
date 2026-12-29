// SPDX-License-Identifier: GPL-3.0-or-later
//! What the storage engine asks for when it starts: which dimensions there are.
use crate::{failure::Failure, loose, meta::Meta};

/// So many go to the caller at once.
const BLOCK: usize = 1024;

/// Gives the UUIDs of all dimensions to `visit`, in blocks and in no order. A row with something else for a UUID is left out. It may take
/// long, and nobody waits for it.
pub(crate) fn all_dimensions(
    meta: &Meta,
    mut visit: impl FnMut(&[[u8; 16]]),
) -> Result<(), Failure> {
    let mut block = Vec::with_capacity(BLOCK);
    let result = meta.read_beside(|work| {
        work.each("SELECT dim_id FROM dimension", [], |row| {
            block.extend(loose::uuid(row, 0));
            if block.len() == BLOCK {
                visit(&block);
                block.clear();
            }
            true
        })
    });
    // also after a failure: a dimension that the storage engine knows early costs nothing
    if !block.is_empty() {
        visit(&block);
    }
    result
}

#[cfg(test)]
mod tests;
