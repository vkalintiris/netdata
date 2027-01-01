// SPDX-License-Identifier: GPL-3.0-or-later
//! What a signal interrupted: the address of a fault, and the functions, by the unwinder of the system.

use std::ffi::{c_int, c_void};

/// The most frames of the handler itself, above the one that the signal interrupted.
const HANDLER_MAX: usize = 32;

/// The address of the fault that raised a signal. Only the kernel sets one: in a signal that a process sent, the same bytes
/// hold a pid and a uid. Async-signal-safe.
///
/// # Safety
///
/// `info` is what the kernel gave to a signal handler with `SA_SIGINFO`, and `_context` too.
pub(crate) unsafe fn fault_address(info: &libc::siginfo_t, _context: *mut c_void) -> Option<u64> {
    const WITH_ADDRESS: [c_int; 4] = [libc::SIGSEGV, libc::SIGBUS, libc::SIGILL, libc::SIGFPE];
    let has_one =
        WITH_ADDRESS.contains(&info.si_signo) && crate::system::is_from_kernel(info.si_code);
    // SAFETY: the kernel sets `si_addr` for these signals when it raises them.
    has_one.then(|| unsafe { info.si_addr() } as usize as u64)
}

/// Writes the addresses that the calls below `pc` return to, innermost first, and tells how many. None when the walk does
/// not get past the handler.
///
/// Async-signal-safe after one first walk, when the unwinder finds the frame tables of a module without a lock
/// (`_dl_find_object()` of glibc 2.35, static musl). Older libraries take the lock of the loader.
///
/// # Safety
///
/// `context` is the third argument of a signal handler with `SA_SIGINFO` that still runs.
pub(crate) unsafe fn frames_below(context: *mut c_void, pc: u64, out: &mut [u64]) -> usize {
    let (mut above, mut count) = (0, 0);
    let mut is_below = false;
    let mut frame = |address: u64| {
        if !is_below {
            // FreeBSD tells the walk of the byte after it: see `below_signal` there
            is_below = address == pc || address == pc.wrapping_add(1);
            above += 1;
            return address != 0 && (is_below || above < HANDLER_MAX);
        }
        let Some(slot) = out.get_mut(count) else {
            return false;
        };
        *slot = address;
        count += 1;
        address != 0
    };
    let walk = || {
        // SAFETY: what "unsynchronized" leaves out is a lock of the `backtrace` crate, which guards its symbolizer and the
        // Windows debug library; the walk itself is that of the unwinder of the platform, which is thread-safe.
        unsafe { backtrace::trace_unsynchronized(|f| frame(f.ip() as u64)) };
    };
    // SAFETY: the caller vouches for the context, and the walk does not unwind.
    unsafe { crate::system::below_signal(context, walk) };
    count
}
