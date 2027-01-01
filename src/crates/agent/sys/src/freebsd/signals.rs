// SPDX-License-Identifier: GPL-3.0-or-later
//! What differs between systems about signals.

use std::ffi::{c_int, c_void};

/// The first and the last real time signal. `libc` has no names for them.
const REAL_TIME: std::ops::RangeInclusive<c_int> = 65..=126;

/// Codes from here on are of signals that were sent, by a process or a timer. Below are those of faults.
const SENT: c_int = 0x10000;

/// Signals that would end a process, though they tell nothing that a daemon has to end for.
pub fn harmless_signals() -> impl Iterator<Item = c_int> {
    [
        libc::SIGUSR1,
        libc::SIGALRM,
        libc::SIGVTALRM,
        libc::SIGPROF,
        libc::SIGIO,
        libc::SIGEMT,
        libc::SIGTSTP,
    ]
    .into_iter()
    .chain(REAL_TIME)
}

/// Whether the kernel raised a signal with this `si_code` because of what the process did. Only then it has an address.
pub(crate) fn is_from_kernel(code: c_int) -> bool {
    code > 0 && code < SENT
}

/// The instruction pointer of the interrupted thread, 0 on an architecture where it is not known.
///
/// # Safety
///
/// `context` is null, or the third argument of a signal handler with `SA_SIGINFO`.
pub(crate) unsafe fn interrupted_at(context: *mut c_void) -> u64 {
    if context.is_null() {
        return 0;
    }
    // SAFETY: the caller vouches for it.
    let context = unsafe { &*context.cast::<libc::ucontext_t>() };
    #[cfg(target_arch = "x86_64")]
    let pc = context.uc_mcontext.mc_rip.cast_unsigned();
    #[cfg(not(target_arch = "x86_64"))]
    let pc = {
        let _ = context;
        0
    };
    pc
}

/// The name of the `si_code` of a signal. Async-signal-safe.
pub fn signal_code_name(signal: c_int, code: c_int) -> Option<&'static str> {
    let name = match (signal, code) {
        (libc::SIGILL, 1) => "ILL_ILLOPC",
        (libc::SIGILL, 2) => "ILL_ILLOPN",
        (libc::SIGILL, 3) => "ILL_ILLADR",
        (libc::SIGILL, 4) => "ILL_ILLTRP",
        (libc::SIGILL, 5) => "ILL_PRVOPC",
        (libc::SIGILL, 6) => "ILL_PRVREG",
        (libc::SIGILL, 7) => "ILL_COPROC",
        (libc::SIGILL, 8) => "ILL_BADSTK",
        // the first two are the other way round on Linux
        (libc::SIGFPE, 1) => "FPE_INTOVF",
        (libc::SIGFPE, 2) => "FPE_INTDIV",
        (libc::SIGFPE, 3) => "FPE_FLTDIV",
        (libc::SIGFPE, 4) => "FPE_FLTOVF",
        (libc::SIGFPE, 5) => "FPE_FLTUND",
        (libc::SIGFPE, 6) => "FPE_FLTRES",
        (libc::SIGFPE, 7) => "FPE_FLTINV",
        (libc::SIGFPE, 8) => "FPE_FLTSUB",
        (libc::SIGFPE, 9) => "FPE_FLTIDO",
        (libc::SIGSEGV, 1) => "SEGV_MAPERR",
        (libc::SIGSEGV, 2) => "SEGV_ACCERR",
        (libc::SIGSEGV, 100) => "SEGV_PKUERR",
        (libc::SIGBUS, 1) => "BUS_ADRALN",
        (libc::SIGBUS, 2) => "BUS_ADRERR",
        (libc::SIGBUS, 3) => "BUS_OBJERR",
        (libc::SIGBUS, 100) => "BUS_OOMERR",
        (libc::SIGTRAP, 1) => "TRAP_BRKPT",
        (libc::SIGTRAP, 2) => "TRAP_TRACE",
        (libc::SIGTRAP, 3) => "TRAP_DTRACE",
        (libc::SIGTRAP, 4) => "TRAP_CAP",
        (_, 0x10001) => "SI_USER",
        (_, 0x10002) => "SI_QUEUE",
        (_, 0x10003) => "SI_TIMER",
        (_, 0x10004) => "SI_ASYNCIO",
        (_, 0x10005) => "SI_MESGQ",
        (_, 0x10006) => "SI_KERNEL",
        (_, 0x10007) => "SI_LWP",
        _ => return None,
    };
    Some(name)
}
