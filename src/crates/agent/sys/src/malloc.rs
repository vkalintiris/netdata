// SPDX-License-Identifier: GPL-3.0-or-later
//! The tuning and the figures of the allocator of glibc. With another one they do nothing and tell nothing.

#[cfg(target_env = "gnu")]
use std::ffi::c_int;

/// Sets the most arenas, the free bytes at the top of one from which they are given back, and the size from which a
/// buffer is mapped on its own. Zero keeps the default of glibc.
pub fn tune_malloc(arenas: usize, trim_threshold: usize, mmap_threshold: usize) {
    #[cfg(target_env = "gnu")]
    for (option, value) in [
        (libc::M_ARENA_MAX, arenas),
        (libc::M_TRIM_THRESHOLD, trim_threshold),
        (libc::M_MMAP_THRESHOLD, mmap_threshold),
    ] {
        if let Ok(value) = c_int::try_from(value)
            && value > 0
        {
            // SAFETY: always safe to call.
            unsafe { libc::mallopt(option, value) };
        }
    }
    #[cfg(not(target_env = "gnu"))]
    let _ = (arenas, trim_threshold, mmap_threshold);
}

/// Bytes that the allocator holds.
pub struct Allocator {
    /// In arenas, used or free.
    pub arenas: usize,
    /// Free in arenas.
    pub free: usize,
    /// Free at the top, so that it could be given back.
    pub releasable: usize,
    /// Mapped for large buffers.
    pub mapped: usize,
}

/// `None` with another allocator than that of glibc, or when it does not tell.
pub fn allocator() -> Option<Allocator> {
    #[cfg(target_env = "gnu")]
    {
        // SAFETY: always safe to call; it takes the locks of the arenas itself.
        let info = unsafe { libc::mallinfo2() };
        (info.hblkhd > 0 || info.fordblks > 0).then_some(Allocator {
            arenas: info.arena,
            free: info.fordblks,
            releasable: info.keepcost,
            mapped: info.hblkhd,
        })
    }
    #[cfg(not(target_env = "gnu"))]
    None
}

/// Gives back the free pages of all arenas, also those between used ones.
pub fn trim_malloc() {
    #[cfg(target_env = "gnu")]
    // SAFETY: always safe to call; it takes the locks of the arenas itself.
    unsafe {
        libc::malloc_trim(0);
    }
}
