// SPDX-License-Identifier: GPL-3.0-or-later
//! The system calls that have no safe wrapper. Everything unsafe of the daemon is here, but the call that installs the crash handlers.

use std::ffi::{CStr, CString, OsStr, c_int, c_void};
use std::io::{self, Write};
use std::os::unix::ffi::OsStrExt;
use std::path::Path;
use std::sync::OnceLock;
use std::sync::atomic::{AtomicU32, AtomicU64, Ordering};

use nix::sys::signal::{SaFlags, SigAction, SigHandler, SigSet, Signal, sigaction};
use nix::unistd::ForkResult;

/// What a handler learns about a deadly signal.
pub struct Deadly<'a> {
    pub signal: c_int,
    pub code: c_int,
    /// Zero for signals without one.
    pub address: u64,
    /// The instruction that was interrupted, zero on an architecture where it is not known.
    pub pc: u64,
    pub thread_id: u64,
    pub thread_name: &'a str,
}

type OnDeadly = Box<dyn Fn(&Deadly<'_>) + Send + Sync>;

/// Signal handlers get no argument of ours, so these have to be global.
static ON_DEADLY: OnceLock<OnDeadly> = OnceLock::new();
/// The log of the daemon.
static CRASH_LOG: OnceLock<CString> = OnceLock::new();

pub const DEADLY: [Signal; 8] = [
    Signal::SIGBUS,
    Signal::SIGSEGV,
    Signal::SIGFPE,
    Signal::SIGILL,
    Signal::SIGABRT,
    Signal::SIGSYS,
    Signal::SIGXCPU,
    Signal::SIGXFSZ,
];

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

fn is_single_threaded() -> bool {
    std::fs::read_dir("/proc/self/task").is_ok_and(|threads| threads.count() == 1)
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

/// Ends the process at once, without the exit handlers of C libraries: they could wait for threads that still run.
pub fn exit_now(code: i32) -> ! {
    nd_log::flush();
    // SAFETY: always safe to call.
    unsafe { libc::_exit(code) }
}

/// Closes what the parent of the daemon left open, above stderr. `kept` stays open, but not for plugins.
pub fn close_inherited_files(kept: Option<c_int>) {
    let first = libc::STDERR_FILENO as libc::c_uint + 1;
    let kept = kept.and_then(|fd| libc::c_uint::try_from(fd).ok());
    let close = |first: libc::c_uint, last: libc::c_uint| {
        // SAFETY: called first in main(), when nothing in this process owns a descriptor above stderr.
        first > last || unsafe { libc::syscall(libc::SYS_close_range, first, last, 0) } == 0
    };
    let closed = match kept.filter(|fd| *fd >= first) {
        Some(fd) => {
            // SAFETY: it changes a flag; a number that is not open gives EBADF.
            unsafe { libc::fcntl(fd as c_int, libc::F_SETFD, libc::FD_CLOEXEC) };
            close(first, fd - 1) && close(fd.saturating_add(1), libc::c_uint::MAX)
        }
        None => close(first, libc::c_uint::MAX),
    };
    if closed {
        return;
    }
    // before Linux 5.9
    let open: Vec<c_int> = std::fs::read_dir("/proc/self/fd")
        .into_iter()
        .flatten()
        .filter_map(|e| e.ok()?.file_name().to_str()?.parse().ok())
        .filter(|fd| *fd > libc::STDERR_FILENO && kept != libc::c_uint::try_from(*fd).ok())
        .collect();
    for fd in open {
        // SAFETY: as above; the descriptor of the listing itself is closed already, which gives EBADF.
        unsafe { libc::close(fd) };
    }
}

/// Larger buffers are mapped, and given back at once. glibc raises its limit of 128 KiB by itself, but no longer when the trim
/// threshold is set, and then each answer of some MB is a new mapping: half the answers per second. A higher value than this
/// brings no more speed; memory of an idle daemon stays the same.
#[cfg(target_env = "gnu")]
const MMAP_THRESHOLD: usize = 4 << 20;

/// Limits the arenas of glibc and when it gives memory back. Zero keeps its default.
pub fn tune_malloc(arenas: usize, trim_threshold: usize) {
    #[cfg(target_env = "gnu")]
    for (option, value) in [
        (libc::M_ARENA_MAX, arenas),
        (libc::M_TRIM_THRESHOLD, trim_threshold),
        (libc::M_MMAP_THRESHOLD, MMAP_THRESHOLD),
    ] {
        if let Ok(value) = c_int::try_from(value)
            && value > 0
        {
            // SAFETY: always safe to call.
            unsafe { libc::mallopt(option, value) };
        }
    }
    #[cfg(not(target_env = "gnu"))]
    let _ = (arenas, trim_threshold);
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

/// Bytes that SQLite has allocated and not freed, for all databases of the process.
pub fn sqlite_memory() -> u64 {
    // SAFETY: a counter of the library, which may be read at any time.
    let used = unsafe { libsqlite3_sys::sqlite3_memory_used() };
    u64::try_from(used).unwrap_or(0)
}

/// Gives back the free pages of all arenas, also those between used ones.
pub fn trim_malloc() {
    #[cfg(target_env = "gnu")]
    // SAFETY: always safe to call; it takes the locks of the arenas itself.
    unsafe {
        libc::malloc_trim(0);
    }
}

/// Bytes in memory that belong to no file.
pub fn anonymous_memory() -> Option<usize> {
    let pages = std::fs::read_to_string("/proc/self/statm").ok()?;
    let mut pages = pages.split_whitespace().skip(1).map(str::parse::<usize>);
    let (resident, shared) = (pages.next()?.ok()?, pages.next()?.ok()?);
    // SAFETY: always safe to call.
    let size = usize::try_from(unsafe { libc::sysconf(libc::_SC_PAGESIZE) }).ok()?;
    Some(resident.saturating_sub(shared) * size)
}

fn check(result: c_int) -> io::Result<c_int> {
    if result == -1 {
        Err(io::Error::last_os_error())
    } else {
        Ok(result)
    }
}

fn scheduling(priority: c_int) -> libc::sched_param {
    // SAFETY: plain numbers, for which zero is valid. musl has more of them than glibc.
    let mut param: libc::sched_param = unsafe { std::mem::zeroed() };
    param.sched_priority = priority;
    param
}

/// The policy of the process and its priority.
pub fn scheduler() -> io::Result<(c_int, c_int)> {
    let mut param = scheduling(0);
    // SAFETY: `param` is valid for the call to write.
    let policy = unsafe {
        check(libc::sched_getparam(0, &mut param))?;
        check(libc::sched_getscheduler(0))?
    };
    Ok((policy, param.sched_priority))
}

/// The lowest and highest priority of a policy.
pub fn priorities(policy: c_int) -> (c_int, c_int) {
    // SAFETY: always safe to call.
    unsafe {
        (
            libc::sched_get_priority_min(policy),
            libc::sched_get_priority_max(policy),
        )
    }
}

pub fn set_scheduler(policy: c_int, priority: c_int) -> io::Result<()> {
    let param = scheduling(priority);
    // SAFETY: `param` is valid for the call to read.
    check(unsafe { libc::sched_setscheduler(0, policy, &param) }).map(drop)
}

pub fn nice_level() -> c_int {
    // SAFETY: always safe to call.
    unsafe { libc::getpriority(libc::PRIO_PROCESS, 0) }
}

/// Adds to the nice level of the process.
pub fn nice(by: c_int) -> io::Result<()> {
    let wanted = nice_level().saturating_add(by).clamp(-20, 19);
    // SAFETY: always safe to call.
    check(unsafe { libc::setpriority(libc::PRIO_PROCESS, 0, wanted) }).map(drop)
}

/// The id of the calling thread.
pub fn thread_id() -> u64 {
    nix::unistd::gettid().as_raw().unsigned_abs().into()
}

/// The first crash: the signal above 32 bits, the thread below. Zero while there is none.
static FIRST: AtomicU64 = AtomicU64::new(0);

/// How long the whole record of a crash may take. A walk over a broken stack, or a lock of the loader that the crash
/// found taken, must not keep the daemon from dying.
const WATCHDOG_S: libc::c_uint = 10;

/// The instruction pointer of the interrupted thread.
fn interrupted_at(context: *mut c_void) -> u64 {
    if context.is_null() {
        return 0;
    }
    // SAFETY: with SA_SIGINFO the third argument is the `ucontext_t` of the interrupted thread.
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

/// Dies of `signal` now, also when it is blocked, as it is inside its own handler.
fn die_now(signal: c_int) -> ! {
    die_of(signal);
    if let Ok(signal) = Signal::try_from(signal) {
        let mut set = SigSet::empty();
        set.add(signal);
        let _ = set.thread_unblock();
    }
    // SAFETY: always safe to call.
    unsafe { libc::_exit(128 + signal) }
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
            // SAFETY: the handler only ends the process; alarm() is always safe to call.
            unsafe {
                let _ = sigaction(Signal::SIGALRM, &action);
                libc::alarm(WATCHDOG_S);
            }
        }
        // the record of the first crash crashed: what it saved is all there will be
        Err(first) if first & 0xffff_ffff == tid & 0xffff_ffff => die_now(first_signal()),
        // another thread: it waits below until the first is saved
        Err(_) => {}
    }
    let mut name = [0u8; 17];
    // SAFETY: PR_GET_NAME writes at most 16 bytes, with the NUL. prctl() only makes a system call.
    unsafe { libc::prctl(libc::PR_GET_NAME, name.as_mut_ptr()) };
    let thread_name = CStr::from_bytes_until_nul(&name)
        .ok()
        .and_then(|n| n.to_str().ok())
        .unwrap_or("");
    let has_address = matches!(
        signal,
        libc::SIGSEGV | libc::SIGBUS | libc::SIGILL | libc::SIGFPE
    );
    // SAFETY: with SA_SIGINFO the kernel gives a valid siginfo.
    let code = unsafe { (*info).si_code };
    // only the kernel gives an address: in a signal that a process sent, the same bytes hold its pid and uid
    let address = if has_address && code > 0 {
        // SAFETY: as above; `si_addr` is set for these signals when the kernel raises them.
        unsafe { (*info).si_addr() as usize as u64 }
    } else {
        0
    };
    if let Some(on_deadly) = ON_DEADLY.get() {
        on_deadly(&Deadly {
            signal,
            code,
            address,
            pc: interrupted_at(context),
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
    let flags = libc::O_WRONLY | libc::O_APPEND | libc::O_CLOEXEC | libc::O_NONBLOCK;
    // opened now: the file of the start can have been rotated away
    // SAFETY: the path ends with a NUL; open() may be called in a handler.
    let file = CRASH_LOG
        .get()
        .map(|path| unsafe { libc::open(path.as_ptr(), flags) });
    let to = file.filter(|fd| *fd >= 0).unwrap_or(libc::STDERR_FILENO);
    // SAFETY: the first `length` bytes of `line` are there; write() may be called in a handler.
    let _ = unsafe { libc::write(to, line.as_ptr().cast(), length) };
}

/// Restores the default action and raises the signal again, so that the parent sees what happened and the kernel can
/// write a core file. The signal is blocked while its handler runs: it arrives when that returns.
fn die_of(signal: c_int) {
    if let Ok(signal) = Signal::try_from(signal) {
        let action = SigAction::new(SigHandler::SigDfl, SaFlags::empty(), SigSet::empty());
        // SAFETY: the default action runs no code of ours.
        let _ = unsafe { sigaction(signal, &action) };
        let _ = nix::sys::signal::raise(signal);
    }
}

/// Calls `on_deadly` on every deadly signal, then lets it kill the process. `on_deadly` runs in a signal handler, on
/// the small stack that Rust gives each thread for it: it must not allocate, lock, or log. When it crashes itself, or
/// takes longer than [`WATCHDOG_S`], the process dies of the first signal.
///
/// # Safety
///
/// `on_deadly` must be async-signal-safe: it runs inside a signal handler, which can interrupt any code, one that holds
/// the lock of the allocator included.
pub unsafe fn install_crash_handlers(
    on_deadly: impl Fn(&Deadly<'_>) + Send + Sync + 'static,
) -> nix::Result<()> {
    // a second call would keep the first closure, which is what tests of a process want
    let _ = ON_DEADLY.set(Box::new(on_deadly));
    let action = SigAction::new(
        SigHandler::SigAction(on_deadly_signal),
        SaFlags::SA_SIGINFO | SaFlags::SA_ONSTACK,
        SigSet::empty(),
    );
    for signal in DEADLY {
        // SAFETY: the handler makes only system calls, and the caller promises the same of `on_deadly`.
        unsafe { sigaction(signal, &action) }?;
    }
    Ok(())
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
    let others = [
        libc::SIGUSR1,
        libc::SIGALRM,
        libc::SIGVTALRM,
        libc::SIGPROF,
        libc::SIGIO,
        libc::SIGPWR,
        libc::SIGSTKFLT,
        libc::SIGTSTP,
    ];
    for signal in others
        .into_iter()
        .chain(libc::SIGRTMIN()..=libc::SIGRTMAX())
    {
        handle(signal, pass)?;
    }
    Ok(())
}

/// Raises again the requests that arrived so far. Call it when their listeners are in place.
pub fn raise_held() {
    let held = HELD.swap(0, Ordering::Relaxed);
    for signal in REQUESTS {
        if held & (1 << signal) != 0 {
            // SAFETY: raising a signal that has a handler.
            unsafe { libc::raise(signal) };
        }
    }
}

pub fn ignore(signal: Signal) -> nix::Result<()> {
    let action = SigAction::new(SigHandler::SigIgn, SaFlags::empty(), SigSet::empty());
    // SAFETY: ignoring a signal runs no code of ours.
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
