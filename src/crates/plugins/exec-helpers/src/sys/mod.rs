// SPDX-License-Identifier: GPL-3.0-or-later
//! Every `unsafe` block of `nd-run` and `ndsudo`: the system calls for which `nix` has no safe function, each behind a
//! small one. The two programs forbid `unsafe` in their own code.

use std::ffi::{CString, c_char};
use std::os::fd::{BorrowedFd, FromRawFd, OwnedFd, RawFd};
use std::ptr;

use nix::errno::Errno;
use nix::sys::signal::{SaFlags, SigAction, SigHandler, SigSet, Signal, sigaction};
use nix::sys::stat::{FileStat, fstat};
use nix::unistd::{self, ForkResult, Pid};

#[cfg(target_os = "freebsd")]
#[path = "freebsd.rs"]
mod platform;
#[cfg(target_os = "linux")]
#[path = "linux.rs"]
mod platform;
#[cfg(target_os = "macos")]
#[path = "macos.rs"]
mod platform;

#[cfg(not(target_os = "macos"))]
mod identity;

#[cfg(not(target_os = "macos"))]
pub use identity::*;
pub use platform::*;

/// What a signal does without a handler. These programs never install one.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Disposition {
    Default,
    Ignore,
}

/// Sets what `signal` does and returns what it did before.
pub fn set_disposition(signal: Signal, disposition: Disposition) -> nix::Result<Disposition> {
    let handler = match disposition {
        Disposition::Default => SigHandler::SigDfl,
        Disposition::Ignore => SigHandler::SigIgn,
    };
    let action = SigAction::new(handler, SaFlags::empty(), SigSet::empty());
    // SAFETY: no handler is installed, so no code can run at a moment that is not safe for it.
    let previous = unsafe { sigaction(signal, &action) }?;
    Ok(match previous.handler() {
        SigHandler::SigIgn => Disposition::Ignore,
        _ => Disposition::Default,
    })
}

/// Gives all signals their usual effect.
#[cfg(not(target_os = "linux"))]
pub fn reset_dispositions() {
    /// `_SIG_MAXSIG` of FreeBSD, where the real time signals are the upper half; the last signal of macOS, which has none.
    const LAST: i32 = if cfg!(target_os = "freebsd") { 128 } else { 31 };
    // SAFETY: all zero is a valid value of this structure: SIG_DFL, no flags, an empty mask.
    let usual: libc::sigaction = unsafe { std::mem::zeroed() };
    for signal in 1..=LAST {
        // Refused for SIGKILL and SIGSTOP, which always have their usual effect, and for numbers without a signal.
        // SAFETY: `usual` lives through the call and names no handler.
        unsafe { libc::sigaction(signal, &usual, ptr::null_mut()) };
    }
}

/// Stops the interval timers, which run on through the start of a program. No other kind of timer does.
pub fn stop_timers() -> nix::Result<()> {
    const REAL_VIRTUAL_AND_PROFILING: std::ops::RangeInclusive<i32> = 0..=2;
    // SAFETY: all zero is a valid value of this structure of integers, and means "no timer".
    let none: libc::itimerval = unsafe { std::mem::zeroed() };
    for timer in REAL_VIRTUAL_AND_PROFILING {
        // SAFETY: `none` lives through the call, and the old value is not asked for.
        Errno::result(unsafe { libc::setitimer(timer as _, &none, ptr::null_mut()) })?;
    }
    Ok(())
}

/// Ends the process at once, without anything that was to run at its exit.
pub fn exit_now(code: u8) -> ! {
    // SAFETY: _exit() has no preconditions, does not return and touches no memory of the process.
    unsafe { libc::_exit(i32::from(code)) }
}

/// Where the C library keeps the environment of the process: a list that ends with a null pointer.
fn environment_of_process() -> *mut *mut *mut c_char {
    #[cfg(not(target_os = "macos"))]
    {
        unsafe extern "C" {
            static mut environ: *mut *mut c_char;
        }
        &raw mut environ
    }
    // macOS promises `environ` to the main program only, not to libraries.
    // SAFETY: the call has no preconditions, and its result is valid as long as the process.
    #[cfg(target_os = "macos")]
    unsafe {
        libc::_NSGetEnviron()
    }
}

/// Forgets the environment, which the caller chose. Libraries look at variables that nobody here thinks of.
///
/// `nd_sys` has such a function too. It is not used because a setuid program should not bring in the crate of the
/// daemon for one line.
pub fn clear_environment() {
    static mut EMPTY: [*mut c_char; 1] = [ptr::null_mut()];
    // SAFETY: there is one thread, so nobody reads the place meanwhile. The new list lives for ever and is empty.
    unsafe { *environment_of_process() = (&raw mut EMPTY).cast() };
}

/// Runs `child` in a new process, which exits with the code that it returns.
pub fn fork(child: impl FnOnce() -> u8) -> nix::Result<Pid> {
    // SAFETY: a fork is a danger only to programs with threads, whose locks the child could find taken for ever. The
    // programs that use this crate start none.
    match unsafe { unistd::fork() }? {
        ForkResult::Parent { child } => Ok(child),
        ForkResult::Child => exit_now(child()),
    }
}

/// Replaces this program by `command`, looked up in the PATH of `environment`. Returns only when that failed.
pub fn exec_in_path(command: &[CString], environment: &[CString]) -> Errno {
    let Some(program) = command.first() else {
        return Errno::EINVAL;
    };
    let mut entries: Vec<*mut c_char> = environment
        .iter()
        .map(|entry| entry.as_ptr().cast_mut())
        .chain([ptr::null_mut()])
        .collect();
    let place = environment_of_process();
    // SAFETY: there is one thread, so nobody reads the place meanwhile. The new list ends with a null pointer, and it
    // and its strings outlive the call. If that returns, the old list is put back before the new one is freed.
    unsafe {
        let previous = *place;
        *place = entries.as_mut_ptr();
        let result = unistd::execvp(program, command);
        *place = previous;
        match result {
            Err(error) => error,
        }
    }
}

/// Takes over a descriptor that the caller of this program passed by its number. Take each number once.
pub fn inherited_descriptor(fd: RawFd) -> nix::Result<OwnedFd> {
    status_of_descriptor(fd)?;
    // SAFETY: the descriptor is open, as was just seen, and came from the caller: nothing in this program owns it.
    Ok(unsafe { OwnedFd::from_raw_fd(fd) })
}

/// `fstat()` for a number that may not be an open descriptor.
pub fn status_of_descriptor(fd: RawFd) -> nix::Result<FileStat> {
    if fd < 0 {
        return Err(Errno::EBADF);
    }
    // SAFETY: the number is not -1, and it is borrowed for one call, which answers EBADF if it is not open.
    fstat(unsafe { BorrowedFd::borrow_raw(fd) })
}
