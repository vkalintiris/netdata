// SPDX-License-Identifier: GPL-3.0-or-later
//! Stack traces: the walk over the frames.

use nd_sys::unix::Interrupted;

use crate::trace::{FRAMES_MAX, Tracer};

impl Tracer {
    /// The trace of the thread that a signal interrupted, from inside its handler, as addresses. Async-signal-safe.
    pub fn of_signal<'a>(&self, interrupted: &Interrupted, out: &'a mut [u8]) -> &'a str {
        let mut frames = [0; FRAMES_MAX];
        self.write_raw(interrupted.pc, interrupted.frames(&mut frames), out)
    }
}

/// Gives the instruction pointers of the calling thread to `frame`, innermost first, until it returns `false`.
///
/// Async-signal-safe after one first call, when the unwinder finds the frame tables of a module without a lock
/// (`_dl_find_object()` of glibc 2.35, static musl). Older libraries take the lock of the loader.
pub(crate) fn walk(mut frame: impl FnMut(u64) -> bool) {
    // SAFETY: what "unsynchronized" leaves out is a lock of the `backtrace` crate, which guards its symbolizer and
    // the Windows debug library; the walk itself is that of the unwinder of the platform, which is thread-safe.
    unsafe { backtrace::trace_unsynchronized(|f| frame(f.ip() as u64)) };
}
