// SPDX-License-Identifier: GPL-3.0-or-later
//! What differs between systems about signals: which ones end a process for nothing, their names, and what a handler reads
//! from the registers of the interrupted thread, for the record of a crash.

use std::ffi::{c_int, c_void};

use super::frames;

/// Signals that would end a process, though they tell nothing that a daemon has to end for. There are no real time signals.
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
}

/// The registers of the interrupted thread.
///
/// # Safety
///
/// `context` is null, or the third argument of a signal handler with `SA_SIGINFO` that still runs.
unsafe fn registers<'a>(context: *mut c_void) -> Option<&'a libc::__darwin_mcontext64> {
    // SAFETY: the caller vouches for it
    unsafe {
        context
            .cast::<libc::ucontext_t>()
            .as_ref()?
            .uc_mcontext
            .as_ref()
    }
}

/// The instruction that was interrupted.
///
/// # Safety
///
/// As for [`registers`].
pub(crate) unsafe fn interrupted_at(context: *mut c_void) -> u64 {
    // SAFETY: the caller vouches for it
    unsafe { registers(context) }.map_or(0, |registers| registers.__ss.__pc)
}

/// The class of an exception of the processor, from its syndrome register.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Exception {
    /// A call of the kernel: the signal was sent.
    SystemCall,
    /// Data, or an instruction, that is not there or may not be used.
    Memory,
    Other,
}

impl Exception {
    fn of(syndrome: u32) -> Self {
        match syndrome >> 26 {
            0x15 => Self::SystemCall,
            0x20 | 0x21 | 0x24 | 0x25 => Self::Memory,
            _ => Self::Other,
        }
    }
}

/// The address of the fault that raised a signal. Async-signal-safe.
///
/// The code of the signal does not tell a fault from a signal that was sent: both have the same. The processor does: it says
/// which exception led to the kernel. Not seen is a signal from another process while the last exception of the thread was a
/// page that had to be loaded: then the address is 0.
///
/// # Safety
///
/// As for [`registers`].
pub(crate) unsafe fn fault_address(info: &libc::siginfo_t, context: *mut c_void) -> Option<u64> {
    // SAFETY: the caller vouches for it
    let registers = unsafe { registers(context) }?;
    // SAFETY: every signal has the field here
    let told = unsafe { info.si_addr() } as usize as u64;
    address_of_fault(
        info.si_signo,
        told,
        Exception::of(registers.__es.__esr),
        registers.__es.__far,
        registers.__ss.__pc,
    )
}

/// `told` is what the signal says, `data` the address that the processor has of an access to memory.
fn address_of_fault(
    signal: c_int,
    told: u64,
    exception: Exception,
    data: u64,
    pc: u64,
) -> Option<u64> {
    let is_fault = match signal {
        libc::SIGSEGV | libc::SIGBUS => match exception {
            Exception::SystemCall => false,
            // the top byte of a pointer can have a mark that is no part of the address
            Exception::Memory => (told ^ data) << 8 == 0,
            // such as a stack pointer that is not aligned
            Exception::Other => told != 0,
        },
        libc::SIGILL | libc::SIGFPE | libc::SIGTRAP => {
            exception != Exception::SystemCall && told == pc
        }
        _ => false,
    };
    is_fault.then_some(told)
}

/// Writes the addresses that the calls below `_pc` return to, innermost first, and tells how many. Async-signal-safe.
///
/// Not with the unwinder of the system: it goes past the frame of the signal, but leaves out the interrupted function.
///
/// # Safety
///
/// As for [`registers`].
pub(crate) unsafe fn frames_below(context: *mut c_void, _pc: u64, out: &mut [u64]) -> usize {
    // SAFETY: the caller vouches for it
    let Some(registers) = (unsafe { registers(context) }) else {
        return 0;
    };
    let registers = &registers.__ss;
    let stack = frames::stack_of_this_thread();
    frames::walk(registers.__lr, registers.__fp, out, |address| {
        // SAFETY: both numbers are in the stack of this thread, which is mapped
        frames::is_record_in(&stack, address).then(|| unsafe {
            std::ptr::with_exposed_provenance::<[u64; 2]>(address as usize).read()
        })
    })
}

/// The name of the `si_code` of a signal. Async-signal-safe.
pub fn signal_code_name(signal: c_int, code: c_int) -> Option<&'static str> {
    let name = match (signal, code) {
        (libc::SIGILL, 1) => "ILL_ILLOPC",
        (libc::SIGILL, 2) => "ILL_ILLTRP",
        (libc::SIGILL, 3) => "ILL_PRVOPC",
        (libc::SIGILL, 4) => "ILL_ILLOPN",
        (libc::SIGILL, 5) => "ILL_ILLADR",
        (libc::SIGILL, 6) => "ILL_PRVREG",
        (libc::SIGILL, 7) => "ILL_COPROC",
        (libc::SIGILL, 8) => "ILL_BADSTK",
        (libc::SIGFPE, 1) => "FPE_FLTDIV",
        (libc::SIGFPE, 2) => "FPE_FLTOVF",
        (libc::SIGFPE, 3) => "FPE_FLTUND",
        (libc::SIGFPE, 4) => "FPE_FLTRES",
        (libc::SIGFPE, 5) => "FPE_FLTINV",
        (libc::SIGFPE, 6) => "FPE_FLTSUB",
        (libc::SIGFPE, 7) => "FPE_INTDIV",
        (libc::SIGFPE, 8) => "FPE_INTOVF",
        (libc::SIGSEGV, 1) => "SEGV_MAPERR",
        (libc::SIGSEGV, 2) => "SEGV_ACCERR",
        (libc::SIGBUS, 1) => "BUS_ADRALN",
        (libc::SIGBUS, 2) => "BUS_ADRERR",
        (libc::SIGBUS, 3) => "BUS_OBJERR",
        (libc::SIGTRAP, 1) => "TRAP_BRKPT",
        (libc::SIGTRAP, 2) => "TRAP_TRACE",
        (_, 0x10001) => "SI_USER",
        (_, 0x10002) => "SI_QUEUE",
        (_, 0x10003) => "SI_TIMER",
        (_, 0x10004) => "SI_ASYNCIO",
        (_, 0x10005) => "SI_MESGQ",
        _ => return None,
    };
    Some(name)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_fault_is_told_from_a_signal_that_was_sent() {
        let syndrome = |class: u32| Exception::of(class << 26 | 0x7f);
        let (sent, data, breakpoint) = (syndrome(0x15), syndrome(0x24), syndrome(0x3c));
        let segv =
            |told, exception, data| address_of_fault(libc::SIGSEGV, told, exception, data, 5);
        assert_eq!(segv(0x10, data, 0x10), Some(0x10));
        assert_eq!(segv(0x10, data, 0x0300_0000_0000_0010), Some(0x10));
        assert_eq!(segv(0x10, data, 0x20), None);
        assert_eq!(segv(0, sent, 0), None);
        let trap = |told, exception| address_of_fault(libc::SIGTRAP, told, exception, 0, 5);
        assert_eq!(trap(5, breakpoint), Some(5));
        assert_eq!(trap(5, sent), None);
        assert_eq!(address_of_fault(libc::SIGABRT, 5, sent, 0, 5), None);
    }
}
