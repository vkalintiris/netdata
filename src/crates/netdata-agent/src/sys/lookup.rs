// SPDX-License-Identifier: GPL-3.0-or-later
//! Queries that give one value of a chart: `src/libnetdata/onewayalloc/onewayalloc.c`.
use super::*;

unsafe extern "C" {
    /// Makes a `ONEWAYALLOC`, the memory for the queries of one thread. A `size_hint` of 0 is the usual size. The caller owns
    /// it and gives it back with `onewayalloc_destroy`. Takes no lock.
    pub fn onewayalloc_create(size_hint: usize) -> *mut c_void;

    /// Frees a `ONEWAYALLOC` with all that is in it. Takes no lock.
    pub fn onewayalloc_destroy(owa: *mut c_void);
}
