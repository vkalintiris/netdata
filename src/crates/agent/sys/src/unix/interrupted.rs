// SPDX-License-Identifier: GPL-3.0-or-later
//! What a signal interrupted: for the handlers of a program that records its own crash.

use std::ffi::c_void;
use std::fmt;

/// The place where a signal stopped a thread.
pub struct Interrupted {
    /// The instruction, 0 on an architecture where it is not known.
    pub pc: u64,
    /// The address of the fault, if this is the signal of one: that of the data that could not be used, or of the instruction
    /// that could not be executed. `None` for a signal that somebody sent.
    pub fault_address: Option<u64>,
    context: *mut c_void,
}

impl fmt::Debug for Interrupted {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Interrupted")
            .field("pc", &self.pc)
            .field("fault_address", &self.fault_address)
            .finish_non_exhaustive()
    }
}

/// Reads what the kernel tells the handler of a signal. Async-signal-safe.
///
/// # Safety
///
/// Both are what a signal handler with `SA_SIGINFO` was called with, as its second and third argument, and the handler does
/// not return before the last use of the result.
pub unsafe fn interrupted(info: *mut libc::siginfo_t, context: *mut c_void) -> Interrupted {
    // SAFETY: the caller vouches for both.
    let (pc, fault_address) = unsafe {
        let pc = crate::system::interrupted_at(context);
        (pc, crate::system::fault_address(&*info, context))
    };
    Interrupted {
        pc,
        fault_address,
        context,
    }
}

impl Interrupted {
    /// The addresses that the calls below [`Self::pc`] return to, innermost first, as many as `out` has room for. Empty when
    /// the way there is not found. A broken stack can make the walk crash: what is worth more has to be done before.
    ///
    /// Async-signal-safe, on Linux and FreeBSD once the unwinder was used before.
    pub fn frames<'a>(&self, out: &'a mut [u64]) -> &'a [u64] {
        // SAFETY: the one who made this vouched that the handler with this context still runs.
        let count = unsafe { crate::system::frames_below(self.context, self.pc, out) };
        out.get(..count).unwrap_or_default()
    }
}

#[cfg(test)]
mod tests {
    use std::ffi::c_int;
    use std::io::Write as _;
    use std::os::unix::process::ExitStatusExt as _;
    use std::process::Stdio;

    use nix::sys::signal::{SaFlags, SigAction, SigHandler, SigSet, Signal, sigaction};

    use super::*;

    extern "C" fn tell(signal: c_int, info: *mut libc::siginfo_t, context: *mut c_void) {
        // SAFETY: these are the arguments, and the result is used here only
        let found = unsafe { interrupted(info, context) };
        // SAFETY: the kernel gives a valid one
        let code = unsafe { (*info).si_code };
        let mut frames = [0; 8];
        let frames = found.frames(&mut frames);
        let mut line = [0u8; 512];
        let mut rest = &mut line[..];
        let address = found.fault_address.map_or(-1, |a| a as i64);
        let _ = write!(rest, "FOUND {signal} {code} {address} {}", found.pc);
        for frame in frames {
            let _ = write!(rest, " {frame}");
        }
        let _ = writeln!(rest);
        let length = 512 - rest.len();
        let _ = nix::unistd::write(std::io::stdout(), &line[..length]);
        crate::exit_now(0);
    }

    #[inline(never)]
    extern "C" fn innermost(fault: u32) -> u32 {
        // SAFETY: that it is none is the purpose of these
        unsafe {
            match fault {
                0 => std::ptr::without_provenance_mut::<u32>(0x10).write_volatile(1),
                1 => {
                    libc::raise(libc::SIGSEGV);
                }
                2 => {
                    libc::pthread_kill(libc::pthread_self(), libc::SIGBUS);
                }
                #[cfg(target_arch = "aarch64")]
                3 => std::arch::asm!(".inst 0"),
                #[cfg(target_arch = "x86_64")]
                3 => std::arch::asm!("ud2"),
                _ => {}
            }
        }
        std::hint::black_box(fault)
    }

    #[inline(never)]
    extern "C" fn middle(fault: u32) -> u32 {
        std::hint::black_box(innermost(std::hint::black_box(fault)) + 1)
    }

    #[inline(never)]
    extern "C" fn outermost(fault: u32) -> u32 {
        std::hint::black_box(middle(std::hint::black_box(fault)) + 1)
    }

    /// In the process that [`of_child`] starts: faults in the asked way, and the handler ends the process.
    fn fault_if_asked() {
        let Some(fault) = nd_test::part().and_then(|f| f.parse().ok()) else {
            return;
        };
        for signal in [Signal::SIGSEGV, Signal::SIGBUS, Signal::SIGILL] {
            let handler = SigHandler::SigAction(tell);
            let action = SigAction::new(handler, SaFlags::SA_SIGINFO, SigSet::empty());
            // SAFETY: the handler makes system calls only
            unsafe { sigaction(signal, &action) }.unwrap();
        }
        let place = |f: extern "C" fn(u32) -> u32| f as usize;
        let places = [innermost, middle, outermost].map(place);
        println!("PLACES {} {} {}", places[0], places[1], places[2]);
        outermost(fault);
        // no fault came, and what follows is for the parent
        crate::exit_now(1);
    }

    /// The signal and the address, and where the three functions of ours are in the trace.
    fn of_child(test: &nd_test::ThisTest, fault: u32) -> (i64, i64, [Option<usize>; 3]) {
        let child = test
            .as_part(&fault.to_string())
            .stderr(Stdio::inherit())
            .output()
            .unwrap();
        let text = String::from_utf8(child.stdout).unwrap();
        assert_eq!(child.status.into_raw(), 0, "{text}");
        let numbers = |mark: &str| -> Vec<i64> {
            let (_, rest) = text.split_once(mark).unwrap_or_else(|| panic!("{text}"));
            let line = rest.lines().next().unwrap();
            line.split_whitespace()
                .map(|n| n.parse().unwrap())
                .collect()
        };
        let (places, found) = (numbers("PLACES"), numbers("FOUND"));
        let trace = &found[3..];
        let at = [0, 1, 2].map(|n| {
            // the functions lie close together: the nearest start before an address is its function
            let start = places[n];
            let next = places.iter().copied().filter(|p| *p > start).min();
            trace
                .iter()
                .position(|at| (start..next.unwrap_or(start + 1024).min(start + 1024)).contains(at))
        });
        (found[0], found[2], at)
    }

    #[test]
    fn a_fault_has_its_address_and_its_callers() {
        fault_if_asked();
        let (signal, address, places) = of_child(&nd_test::this_test!(), 0);
        assert_eq!((signal, address), (libc::SIGSEGV.into(), 0x10));
        let [Some(first), Some(second), Some(third)] = places else {
            panic!("{places:?}");
        };
        assert_eq!(first, 0);
        assert!(first < second && second < third, "{places:?}");
    }

    #[test]
    fn a_signal_that_was_sent_has_no_address_but_callers() {
        fault_if_asked();
        let test = nd_test::this_test!();
        for (fault, signal) in [(1, libc::SIGSEGV), (2, libc::SIGBUS)] {
            let (found, address, places) = of_child(&test, fault);
            assert_eq!((found, address), (signal.into(), -1));
            assert!(places[1] < places[2] && places[1].is_some(), "{places:?}");
        }
    }

    #[test]
    fn an_instruction_that_does_not_exist_has_its_own_address() {
        fault_if_asked();
        let (signal, address, places) = of_child(&nd_test::this_test!(), 3);
        assert_eq!(signal, libc::SIGILL.into());
        assert!(address > 0);
        assert_eq!(places[0], Some(0));
    }
}
