// SPDX-License-Identifier: GPL-3.0-or-later
//! What the daemon asks of the system in places where it has to be careful: copying the process, its environment, what it
//! inherited, and its signals. The `unsafe` code of the daemon on Unix is here. The calls that are sound anywhere are those
//! of `nd-sys`.

use std::ffi::{CString, OsStr, c_int, c_void};
use std::io::{self, Write};
use std::os::fd::AsFd;
use std::os::unix::ffi::OsStrExt;
use std::path::Path;
use std::sync::atomic::{AtomicU32, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, OnceLock};

use nix::fcntl::{OFlag, open};
use nix::sys::signal::{SaFlags, SigAction, SigHandler, SigSet, Signal, raise, sigaction};
use nix::sys::stat::Mode;
use nix::unistd::{ForkResult, alarm, write};

use nd_status_file::trace::Tracer;
use nd_status_file::{Crash, CrashWriter, ExitReason, ExitTracker, Recorded, SignalCode};
use nd_sys::unix::{Interrupted, interrupted};
use nd_sys::{is_single_threaded, nice_level, thread_id};

/// What a handler learns about a deadly signal.
struct Deadly<'a> {
    signal: c_int,
    code: c_int,
    interrupted: &'a Interrupted,
    thread_id: u64,
    thread_name: &'a str,
}

type OnDeadly = Box<dyn Fn(&Deadly<'_>) + Send + Sync>;

/// Signal handlers get no argument of ours, so these have to be global.
static ON_DEADLY: OnceLock<OnDeadly> = OnceLock::new();
/// The log of the daemon.
static CRASH_LOG: OnceLock<CString> = OnceLock::new();

fn deadly_signals() -> impl Iterator<Item = Signal> {
    let signals = nd_sys::unix::DEADLY_SIGNALS.iter();
    signals.filter_map(|signal| Signal::try_from(*signal).ok())
}

/// Starts a copy of the process.
///
/// `None` when other threads run: the copy would have only the calling one, and every lock that another one holds
/// would stay locked.
pub fn fork() -> Option<nix::Result<ForkResult>> {
    if !is_single_threaded() {
        return None;
    }
    // SAFETY: the process has one thread, so the child has all of the parent and may do anything the parent may.
    Some(unsafe { nix::unistd::fork() })
}

/// Changes the environment of the daemon. `false`, and no change, when other threads run, which may be reading it.
pub fn set_environment(name: &str, value: &OsStr) -> bool {
    if !is_single_threaded() {
        return false;
    }
    // SAFETY: the process has one thread, so nobody reads the environment meanwhile.
    unsafe { std::env::set_var(name, value) };
    true
}

/// As [`set_environment`], for a variable that is to go away.
#[cfg(target_os = "macos")]
pub fn remove_environment(name: &str) -> bool {
    if !is_single_threaded() {
        return false;
    }
    // SAFETY: as in `set_environment`.
    unsafe { std::env::remove_var(name) };
    true
}

/// Ends the process at once, without the exit handlers of C libraries: they could wait for threads that still run.
pub fn exit_now(code: i32) -> ! {
    nd_log::flush();
    nd_sys::exit_now(code)
}

/// Closes what the parent of the daemon left open, above stderr. `kept` stays open, but not for plugins.
pub fn close_inherited_files(kept: Option<c_int>) {
    let first = libc::STDERR_FILENO as libc::c_uint + 1;
    let kept = kept.and_then(|fd| libc::c_uint::try_from(fd).ok());
    let close = |first: libc::c_uint, last: libc::c_uint| {
        // SAFETY: called first in main(), when nothing in this process owns a descriptor above stderr.
        first > last || unsafe { nd_sys::unix::close_range(first, last) }.is_ok()
    };
    let closed = match kept.filter(|fd| *fd >= first) {
        Some(fd) => {
            // a number that is not open gives EBADF, which changes nothing
            let _ = nd_sys::unix::set_close_on_exec(fd as c_int);
            close(first, fd - 1) && close(fd.saturating_add(1), libc::c_uint::MAX)
        }
        None => close(first, libc::c_uint::MAX),
    };
    if closed {
        return;
    }
    // before Linux 5.9
    let open = nd_sys::unix::open_descriptors().into_iter();
    for fd in
        open.filter(|fd| *fd > libc::STDERR_FILENO && kept != libc::c_uint::try_from(*fd).ok())
    {
        // as above; the descriptor of the listing itself is closed already, which gives EBADF
        let _ = nix::unistd::close(fd);
    }
}

/// Adds to the nice level of the process.
pub fn nice(by: c_int) -> io::Result<()> {
    nd_sys::set_nice_level(nice_level().saturating_add(by).clamp(-20, 19))
}

/// The first crash: the signal above 32 bits, the thread below. Zero while there is none.
static FIRST: AtomicU64 = AtomicU64::new(0);

/// How long the whole record of a crash may take. A walk over a broken stack, or a lock of the loader that the crash
/// found taken, must not keep the daemon from dying.
const WATCHDOG_S: libc::c_uint = 10;

/// Dies of `signal` now, also when it is blocked, as it is inside its own handler.
fn die_now(signal: c_int) -> ! {
    die_of(signal);
    if let Ok(signal) = Signal::try_from(signal) {
        let mut set = SigSet::empty();
        set.add(signal);
        let _ = set.thread_unblock();
    }
    nd_sys::exit_now(128 + signal)
}

fn first_signal() -> c_int {
    c_int::try_from(FIRST.load(Ordering::SeqCst) >> 32).unwrap_or(libc::SIGABRT)
}

extern "C" fn on_watchdog(_: c_int) {
    die_now(first_signal());
}

extern "C" fn on_deadly_signal(signal: c_int, info: *mut libc::siginfo_t, context: *mut c_void) {
    let tid = thread_id();
    let this = u64::from(signal.unsigned_abs()) << 32 | (tid & 0xffff_ffff);
    match FIRST.compare_exchange(0, this, Ordering::SeqCst, Ordering::SeqCst) {
        Ok(_) => {
            let action = SigAction::new(
                SigHandler::Handler(on_watchdog),
                SaFlags::SA_ONSTACK,
                SigSet::empty(),
            );
            // SAFETY: the handler only ends the process.
            let _ = unsafe { sigaction(Signal::SIGALRM, &action) };
            alarm::set(WATCHDOG_S);
            // `abort()` of FreeBSD blocks all signals but its own. What the watchdog and a second crash raise must arrive
            let mut needed = SigSet::from_iter(deadly_signals());
            needed.add(Signal::SIGALRM);
            if let Ok(signal) = Signal::try_from(signal) {
                needed.remove(signal);
            }
            let _ = needed.thread_unblock();
        }
        // the record of the first crash crashed: what it saved is all there will be
        Err(first) if first & 0xffff_ffff == tid & 0xffff_ffff => die_now(first_signal()),
        // another thread: it waits below until the first is saved
        Err(_) => {}
    }
    let mut name = [0u8; 32];
    let thread_name = nd_sys::thread_name(&mut name);
    // SAFETY: with SA_SIGINFO the kernel gives a valid siginfo.
    let code = unsafe { (*info).si_code };
    if let Some(on_deadly) = ON_DEADLY.get() {
        // SAFETY: these are the arguments of this handler, which still runs when they were used.
        let interrupted = unsafe { interrupted(info, context) };
        on_deadly(&Deadly {
            signal,
            code,
            interrupted: &interrupted,
            thread_id: tid,
            thread_name,
        });
    }
    // the lines before a crash are those that explain it
    nd_log::flush();
    tell_crash(signal, thread_name);
    let first = first_signal();
    if first == signal {
        die_of(signal);
    } else {
        die_now(first);
    }
}

/// Where a crash is told of: in this file, or on stderr, which goes to the journal or to the log of the container.
pub fn log_crashes_to(file: Option<&Path>) {
    if let Some(file) = file.and_then(|file| CString::new(file.as_os_str().as_bytes()).ok()) {
        // only the first call counts, as for the handlers
        let _ = CRASH_LOG.set(file);
    }
}

/// Writes a line to the log, in a signal handler: with system calls only.
fn tell_crash(signal: c_int, thread_name: &str) {
    let mut line = [0u8; 256];
    let size = line.len();
    let mut rest = &mut line[..];
    let name = Signal::try_from(signal).map_or("a signal", Signal::as_str);
    // formatting text and numbers takes no memory; what does not fit is cut
    let _ = writeln!(
        rest,
        "comm=netdata source=daemon level=emergency tid={} thread={thread_name} \
         msg=\"netdata dies of {name}. The status file has the details.\"",
        thread_id()
    );
    let length = size - rest.len();
    let flags = OFlag::O_WRONLY | OFlag::O_APPEND | OFlag::O_CLOEXEC | OFlag::O_NONBLOCK;
    // opened now: the file of the start can have been rotated away
    // a path that is a `CStr` takes no memory
    let file = CRASH_LOG
        .get()
        .and_then(|path| open(path.as_c_str(), flags, Mode::empty()).ok());
    let stderr = io::stderr();
    let to = file.as_ref().map_or(stderr.as_fd(), AsFd::as_fd);
    let _ = write(to, line.get(..length).unwrap_or_default());
}

/// Restores the default action and raises the signal again, so that the parent sees what happened and the kernel can
/// write a core file. The signal is blocked while its handler runs: it arrives when that returns.
fn die_of(signal: c_int) {
    if let Ok(signal) = Signal::try_from(signal) {
        let _ = without_handler(signal, SigHandler::SigDfl);
        let _ = raise(signal);
    }
}

/// Calls `on_deadly` on every deadly signal, then lets it kill the process. `on_deadly` runs in a signal handler: it
/// must not allocate, lock, or log. When it crashes itself, or takes longer than [`WATCHDOG_S`], the process dies of
/// the first signal.
///
/// Only for `SIGSEGV`, which a stack overflow raises, does the handler run on the alternate stack that Rust gives each
/// thread; on macOS for `SIGBUS` too, which it is there on all threads but the first. That has 8 KiB on most processors, of which the kernel's copy of the registers takes over 3: there is room
/// for one record and its stack trace, not for a second signal on top. So the other signals use the stack of the
/// thread, and a fault inside their handler finds the alternate one empty. A fault inside the handler of `SIGSEGV`
/// ends in `SIGSEGV` also when there is no room.
///
/// # Safety
///
/// `on_deadly` must be async-signal-safe: it runs inside a signal handler, which can interrupt any code, one that holds
/// the lock of the allocator included.
unsafe fn install_crash_handlers(
    on_deadly: impl Fn(&Deadly<'_>) + Send + Sync + 'static,
) -> nix::Result<()> {
    // a second call would keep the first closure, which is what tests of a process want
    let _ = ON_DEADLY.set(Box::new(on_deadly));
    for signal in deadly_signals() {
        let mut flags = SaFlags::SA_SIGINFO;
        let of_overflow = nd_sys::unix::OVERFLOW_SIGNALS.contains(&(signal as c_int));
        flags.set(SaFlags::SA_ONSTACK, of_overflow);
        let action = SigAction::new(
            SigHandler::SigAction(on_deadly_signal),
            flags,
            SigSet::empty(),
        );
        // SAFETY: the handler makes only system calls, and the caller promises the same of `on_deadly`.
        unsafe { sigaction(signal, &action) }?;
    }
    Ok(())
}

fn reason_of(signal: c_int) -> ExitReason {
    match Signal::try_from(signal) {
        Ok(Signal::SIGBUS) => ExitReason::SIGBUS,
        Ok(Signal::SIGFPE) => ExitReason::SIGFPE,
        Ok(Signal::SIGILL) => ExitReason::SIGILL,
        // where a trap is how a compiler ends a program that went wrong, as on Windows
        Ok(Signal::SIGABRT | Signal::SIGTRAP) => ExitReason::SIGABRT,
        Ok(Signal::SIGSYS) => ExitReason::SIGSYS,
        Ok(Signal::SIGXCPU) => ExitReason::SIGXCPU,
        Ok(Signal::SIGXFSZ) => ExitReason::SIGXFSZ,
        _ => ExitReason::SIGSEGV,
    }
}

/// Makes deadly signals leave a record.
pub fn watch_crashes(writer: Arc<CrashWriter>, exit: Arc<ExitTracker>) -> io::Result<()> {
    // everything that the trace needs is made now
    let tracer = Tracer::new();
    let buffer = Mutex::new(vec![0; 4096]);
    // on macOS the first lock takes memory
    drop(nd_base::lock(&buffer));
    let on_deadly = move |signal: &Deadly<'_>| {
        let reason = reason_of(signal.signal);
        exit.add(reason);
        let recorded = writer.record(&Crash {
            reason,
            signal: Some(SignalCode {
                signo: signal.signal,
                code: signal.code,
            }),
            // zero for signals without one
            fault_address: signal.interrupted.fault_address.unwrap_or(0),
            thread_id: signal.thread_id,
            thread_name: signal.thread_name,
            worker_job_id: 0,
            will_capture_stack_trace: true,
        });
        #[cfg(test)]
        super::crashes::fault_in_handler();
        // the record is saved: whatever the walk over the stack does, it stays
        if let Recorded::Saved(record) = recorded
            && record.wants_stack_trace()
            && let Ok(mut out) = buffer.try_lock()
        {
            record.stack_trace(tracer.of_signal(signal.interrupted, &mut out), "");
        }
    };
    // SAFETY: it sets atomics, writes the record with system calls (`CrashWriter::record`), takes its buffer with
    // `try_lock` and walks the stack into it (`Tracer::of_signal`): no memory, no lock that is waited for.
    unsafe { install_crash_handlers(on_deadly) }.map_err(io::Error::from)
}

/// Dies of SIGABRT, without a visit to the crash handler: the caller recorded why.
pub fn abort() -> ! {
    nd_log::flush();
    die_of(libc::SIGABRT);
    exit_now(1)
}

/// The signals that ask the daemon for something.
const REQUESTS: [c_int; 5] = [
    libc::SIGHUP,
    libc::SIGINT,
    libc::SIGQUIT,
    libc::SIGTERM,
    libc::SIGUSR2,
];

/// One bit for each of [`REQUESTS`] that arrived before anybody listened.
static HELD: AtomicU32 = AtomicU32::new(0);

extern "C" fn hold(signal: c_int) {
    HELD.fetch_or(1 << signal, Ordering::Relaxed);
}

extern "C" fn pass(_signal: c_int) {}

fn handle(signal: c_int, handler: extern "C" fn(c_int)) -> io::Result<()> {
    // SAFETY: zeroes are a valid `sigaction`, with an empty mask.
    let mut action: libc::sigaction = unsafe { std::mem::zeroed() };
    action.sa_sigaction = handler as *const () as libc::sighandler_t;
    action.sa_flags = libc::SA_RESTART;
    // SAFETY: the handlers of this module do nothing but an atomic operation.
    match unsafe { libc::sigaction(signal, &action, std::ptr::null_mut()) } {
        0 => Ok(()),
        _ => Err(io::Error::last_os_error()),
    }
}

/// Keeps the daemon alive through every signal that C blocks: requests are held until [`raise_held`], the others do
/// nothing. These are handlers, not `SIG_IGN` or a mask, because a child inherits those two and not a handler.
///
/// `SIGTRAP` keeps its default: a handler that returns from a trap instruction can run into it for ever.
pub fn survive_signals() -> io::Result<()> {
    for signal in REQUESTS {
        handle(signal, hold)?;
    }
    for signal in nd_sys::unix::harmless_signals() {
        handle(signal, pass)?;
    }
    Ok(())
}

/// Raises again the requests that arrived so far. Call it when their listeners are in place.
pub fn raise_held() {
    let held = HELD.swap(0, Ordering::Relaxed);
    for signal in REQUESTS {
        if held & (1 << signal) != 0 {
            if let Ok(signal) = Signal::try_from(signal) {
                let _ = raise(signal);
            }
        }
    }
}

pub fn ignore(signal: Signal) -> nix::Result<()> {
    without_handler(signal, SigHandler::SigIgn)
}

/// Gives `signal` its default action or ignores it: `handler` is `SigDfl` or `SigIgn`.
fn without_handler(signal: Signal, handler: SigHandler) -> nix::Result<()> {
    debug_assert!(matches!(handler, SigHandler::SigDfl | SigHandler::SigIgn));
    let action = SigAction::new(handler, SaFlags::empty(), SigSet::empty());
    // SAFETY: neither runs code of ours.
    unsafe { sigaction(signal, &action) }.map(drop)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn with_threads_nothing_is_done_that_needs_one() {
        let (stop, stopped) = std::sync::mpsc::channel::<()>();
        let other = std::thread::spawn(move || stopped.recv());
        assert!(fork().is_none());
        assert!(!set_environment("NETDATA_TEST_ONLY", "1".as_ref()));
        assert!(std::env::var_os("NETDATA_TEST_ONLY").is_none());
        drop(stop);
        assert!(other.join().unwrap().is_err());
    }
}
