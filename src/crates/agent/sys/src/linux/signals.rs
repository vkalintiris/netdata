// SPDX-License-Identifier: GPL-3.0-or-later
//! What differs between systems about signals.

use std::ffi::{c_int, c_void};

/// Signals that would end a process, though they tell nothing that a daemon has to end for.
pub fn harmless_signals() -> impl Iterator<Item = c_int> {
    [
        libc::SIGUSR1,
        libc::SIGALRM,
        libc::SIGVTALRM,
        libc::SIGPROF,
        libc::SIGIO,
        libc::SIGPWR,
        libc::SIGSTKFLT,
        libc::SIGTSTP,
    ]
    .into_iter()
    .chain(libc::SIGRTMIN()..=libc::SIGRTMAX())
}

/// Whether the kernel raised a signal with this `si_code` because of what the process did. Only then it has an address: in a
/// signal that a process sent, the same bytes hold a pid and a uid.
pub(crate) fn is_from_kernel(code: c_int) -> bool {
    code > 0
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
    let pc = usize::try_from(libc::REG_RIP)
        .ok()
        .and_then(|register| context.uc_mcontext.gregs.get(register))
        .map_or(0, |pc| pc.cast_unsigned());
    #[cfg(target_arch = "aarch64")]
    let pc = context.uc_mcontext.pc;
    #[cfg(target_arch = "arm")]
    let pc = u64::from(context.uc_mcontext.arm_pc);
    #[cfg(not(any(target_arch = "x86_64", target_arch = "aarch64", target_arch = "arm")))]
    let pc = {
        let _ = context;
        0
    };
    pc
}

/// Runs `walk`, from which an unwinder has to find the way to the code that a signal interrupted. The unwinders here know
/// the frame of a signal.
///
/// # Safety
///
/// `context` is the third argument of a signal handler with `SA_SIGINFO` that still runs. `walk` does not unwind.
pub(crate) unsafe fn below_signal(_context: *mut c_void, walk: impl FnOnce()) {
    walk();
}

/// The name of the `si_code` of a signal. Async-signal-safe.
pub fn signal_code_name(signal: c_int, code: c_int) -> Option<&'static str> {
    let names: &[&str] = match signal {
        libc::SIGILL => &[
            "ILL_ILLOPC",
            "ILL_ILLOPN",
            "ILL_ILLADR",
            "ILL_ILLTRP",
            "ILL_PRVOPC",
            "ILL_PRVREG",
            "ILL_COPROC",
            "ILL_BADSTK",
            "ILL_BADIADDR",
        ],
        libc::SIGFPE => &[
            "FPE_INTDIV",
            "FPE_INTOVF",
            "FPE_FLTDIV",
            "FPE_FLTOVF",
            "FPE_FLTUND",
            "FPE_FLTRES",
            "FPE_FLTINV",
            "FPE_FLTSUB",
            "",
            "",
            "",
            "",
            "",
            "FPE_FLTUNK",
            "FPE_CONDTRAP",
        ],
        libc::SIGSEGV => &[
            "SEGV_MAPERR",
            "SEGV_ACCERR",
            "SEGV_BNDERR",
            "SEGV_PKUERR",
            "SEGV_ACCADI",
            "SEGV_ADIDERR",
            "SEGV_ADIPERR",
            "SEGV_MTEAERR",
            "SEGV_MTESERR",
            "SEGV_CPERR",
        ],
        libc::SIGBUS => &[
            "BUS_ADRALN",
            "BUS_ADRERR",
            "BUS_OBJERR",
            "BUS_MCEERR_AR",
            "BUS_MCEERR_AO",
        ],
        libc::SIGTRAP => &[
            "TRAP_BRKPT",
            "TRAP_TRACE",
            "TRAP_BRANCH",
            "TRAP_HWBKPT",
            "TRAP_UNK",
        ],
        _ => &[],
    };
    let specific = usize::try_from(code)
        .ok()
        .and_then(|code| names.get(code.checked_sub(1)?))
        .filter(|name| !name.is_empty());
    if let Some(name) = specific {
        return Some(name);
    }
    Some(match code {
        0 => "SI_USER",
        -1 => "SI_QUEUE",
        -2 => "SI_TIMER",
        -3 => "SI_MESGQ",
        -4 => "SI_ASYNCIO",
        -5 => "SI_SIGIO",
        -6 => "SI_TKILL",
        -7 => "SI_DETHREAD",
        -60 => "SI_ASYNCNL",
        128 => "SI_KERNEL",
        _ => return None,
    })
}
