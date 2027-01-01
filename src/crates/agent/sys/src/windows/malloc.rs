// SPDX-License-Identifier: GPL-3.0-or-later
//! The heap of Windows has no such settings and figures, and gives memory back by itself.

use crate::Allocator;

pub fn tune_malloc(_arenas: usize, _trim_threshold: usize, _mmap_threshold: usize) {}

/// Always `None`.
pub fn allocator() -> Option<Allocator> {
    None
}

pub fn trim_malloc() {}
