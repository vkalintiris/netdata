// SPDX-License-Identifier: GPL-3.0-or-later
//! Saving the status from a signal handler after a crash.
//!
//! A handler may not allocate or lock. So every save of the session also renders the parts of the status that a
//! crash does not change, and publishes them in a [`Slot`]. The handler takes them out and writes the file with
//! system calls, formatting only the members of the crash in between.

use std::ffi::{CStr, CString};
use std::fmt::{self, Write as _};
use std::os::fd::{AsFd, OwnedFd};
use std::os::unix::ffi::OsStrExt;
use std::sync::atomic::{AtomicBool, AtomicU8, AtomicU64, AtomicUsize, Ordering};

use nix::errno::Errno;
use nix::fcntl::{AT_FDCWD, OFlag, open, renameat};
use nix::poll::{PollTimeout, poll};
use nix::sys::stat::{FileStat, Mode, SFlag, fchmod, fstat, lstat};
use nix::unistd::{fsync, ftruncate, write};

use crate::exit::ExitReason;
use crate::status::{SHORT_MAX, Status, TRACE_MAX, cut};
use crate::store::{Locations, STATUS_FILENAME};
use slot::Slot;

/// The `unsafe` of this module; stack traces have theirs in `trace/raw.rs`.
mod slot {
    use std::ptr::null_mut;
    use std::sync::atomic::{AtomicPtr, Ordering};

    /// A value that writers replace and that one reader can take for good, without locks.
    pub(super) struct Slot<T>(AtomicPtr<T>);

    impl<T: Send + Sync> Slot<T> {
        pub(super) const fn new() -> Self {
            Self(AtomicPtr::new(null_mut()))
        }

        /// Replaces the value. It allocates and frees: not for signal handlers.
        pub(super) fn put(&self, value: T) {
            let old = self
                .0
                .swap(Box::into_raw(Box::new(value)), Ordering::AcqRel);
            if !old.is_null() {
                // SAFETY: the pointer came from Box::into_raw() and the swap gave it to this call alone:
                // take() removes a pointer before anybody gets a reference to it.
                drop(unsafe { Box::from_raw(old) });
            }
        }

        /// Takes the value out and never frees it. Async-signal-safe.
        pub(super) fn take(&self) -> Option<&'static T> {
            let value = self.0.swap(null_mut(), Ordering::AcqRel);
            // SAFETY: the swap removed the pointer from the slot, so no later put() can free it.
            unsafe { value.as_ref() }
        }
    }

    impl<T> Drop for Slot<T> {
        fn drop(&mut self) {
            let value = *self.0.get_mut();
            if !value.is_null() {
                // SAFETY: from Box::into_raw(), and nothing else can reach it any more.
                drop(unsafe { Box::from_raw(value) });
            }
        }
    }
}

/// The prefix of stack traces that are only notes.
pub(crate) const INFO_PREFIX: &str = "info: ";
pub(crate) const WILL_CAPTURE: &str =
    "info: will now attempt to get stack trace - if you see this message, we couldn't get it.";
pub(crate) const NO_BACKEND: &str = "info: no stack trace backend available";
const NOT_SAFE: &str = "info: not safe to get a stack trace for this signal using this backend";

/// A signal number and its `si_code`.
#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub struct SignalCode {
    pub signo: i32,
    pub code: i32,
}

impl fmt::Display for SignalCode {
    /// Such as `SIGSEGV/SEGV_MAPERR`, with numbers for what has no name. Does not allocate.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        use nix::sys::signal::Signal;

        match Signal::try_from(self.signo) {
            // C's name of SIGIO
            Ok(Signal::SIGIO) => f.write_str("SIGPOLL")?,
            Ok(signal) => f.write_str(signal.as_str())?,
            Err(_) => write!(f, "{}", self.signo)?,
        }
        f.write_str("/")?;

        let names: &[&str] = match self.signo {
            nix::libc::SIGILL => &[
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
            nix::libc::SIGFPE => &[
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
            nix::libc::SIGSEGV => &[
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
            nix::libc::SIGBUS => &[
                "BUS_ADRALN",
                "BUS_ADRERR",
                "BUS_OBJERR",
                "BUS_MCEERR_AR",
                "BUS_MCEERR_AO",
            ],
            nix::libc::SIGTRAP => &[
                "TRAP_BRKPT",
                "TRAP_TRACE",
                "TRAP_BRANCH",
                "TRAP_HWBKPT",
                "TRAP_UNK",
            ],
            _ => &[],
        };
        let specific = usize::try_from(self.code)
            .ok()
            .and_then(|c| names.get(c.checked_sub(1)?))
            .filter(|name| !name.is_empty());
        match (specific, self.code) {
            (Some(name), _) => f.write_str(name),
            (None, 0) => f.write_str("SI_USER"),
            (None, -1) => f.write_str("SI_QUEUE"),
            (None, -2) => f.write_str("SI_TIMER"),
            (None, -3) => f.write_str("SI_MESGQ"),
            (None, -4) => f.write_str("SI_ASYNCIO"),
            (None, -5) => f.write_str("SI_SIGIO"),
            (None, -6) => f.write_str("SI_TKILL"),
            (None, -7) => f.write_str("SI_DETHREAD"),
            (None, -60) => f.write_str("SI_ASYNCNL"),
            (None, 128) => f.write_str("SI_KERNEL"),
            (None, code) => write!(f, "{code}"),
        }
    }
}

/// What a signal handler knows about a crash. Building it must not allocate. `reason` is added to the reasons of
/// the last save; include the ones set since.
#[derive(Clone, Copy, Debug)]
pub struct Crash<'a> {
    pub reason: ExitReason,
    pub signal: Option<SignalCode>,
    /// `si_addr` for SIGSEGV, SIGBUS, SIGILL and SIGFPE, else zero.
    pub fault_address: u64,
    pub thread_id: u64,
    pub thread_name: &'a str,
    /// The last worker job of the thread.
    pub worker_job_id: u64,
    /// The handler will call [`CrashRecord::stack_trace`].
    pub will_capture_stack_trace: bool,
}

/// What the handler needs of the last saved status.
struct Snapshot {
    /// The file up to the value of `agent.exit_reason`.
    head: String,
    /// From there to the members of `fatal` that a crash changes.
    middle: String,
    exit_reason: ExitReason,
    thread: String,
    thread_id: u64,
    function: String,
    signal_code: String,
    fault_address: String,
    worker_job_id: u64,
    stack_trace: String,
    has_backend: bool,
}

/// The `fatal` members that the handler writes.
const CHANGED: [&str; 7] = [
    "thread",
    "thread_id",
    "function",
    "signal_code",
    "fault_address",
    "worker_job_id",
    "stack_trace",
];

impl Snapshot {
    fn of(status: &Status) -> Option<Snapshot> {
        let mut root = serde_json::to_value(status).ok()?;
        let top = root.as_object_mut()?;
        let mut agent = top.remove("agent")?;
        let mut fatal = top.remove("fatal")?;
        agent.as_object_mut()?.remove("exit_reason");
        for key in CHANGED {
            fatal.as_object_mut()?.remove(key);
        }

        // every object here has members, so dropping its brace leaves room for more after a comma
        let open = |value: &serde_json::Value| {
            let mut text = value.to_string();
            text.pop();
            text
        };
        let f = &status.fatal;
        let text = |keep: bool, value: &str| {
            if keep {
                value.to_string()
            } else {
                String::new()
            }
        };
        Some(Snapshot {
            head: format!(
                "{},\"agent\":{},\"exit_reason\":",
                open(&root),
                open(&agent)
            ),
            middle: format!("}},\"fatal\":{}", open(&fatal)),
            exit_reason: status.agent.exit_reason,
            thread: text(f.thread != "NO_NAME", &f.thread),
            thread_id: f.thread_id,
            // the step of a startup or shutdown says less than the crashing thread
            function: text(
                !f.function.starts_with("startup(") && !f.function.starts_with("shutdown("),
                &f.function,
            ),
            signal_code: f.signal_code.clone(),
            fault_address: f.fault_address.clone(),
            worker_job_id: f.worker_job_id,
            stack_trace: text(!f.stack_trace.starts_with(INFO_PREFIX), &f.stack_trace),
            has_backend: !status.agent.stack_traces.is_empty(),
        })
    }
}

/// Writes to a descriptor, and remembers a failure.
struct Sink {
    fd: OwnedFd,
    failed: bool,
}

impl fmt::Write for Sink {
    fn write_str(&mut self, text: &str) -> fmt::Result {
        let mut data = text.as_bytes();
        while !data.is_empty() {
            match write(self.fd.as_fd(), data) {
                Ok(n) if n > 0 => data = data.get(n..).unwrap_or_default(),
                Err(nix::errno::Errno::EINTR) => {}
                _ => {
                    self.failed = true;
                    return Err(fmt::Error);
                }
            }
        }
        Ok(())
    }
}

/// Writes text escaped for the inside of a JSON string.
struct Escaped<'a>(&'a mut Sink);

impl fmt::Write for Escaped<'_> {
    fn write_str(&mut self, mut text: &str) -> fmt::Result {
        while let Some(at) = text.find(|c: char| c < ' ' || c == '"' || c == '\\') {
            let (plain, rest) = text.split_at(at);
            self.0.write_str(plain)?;
            let mut chars = rest.chars();
            match chars.next() {
                Some('\n') => self.0.write_str("\\n")?,
                Some(c @ ('"' | '\\')) => write!(self.0, "\\{c}")?,
                Some(c) => write!(self.0, "\\u{:04x}", u32::from(c))?,
                None => {}
            }
            text = chars.as_str();
        }
        self.0.write_str(text)
    }
}

/// The thread name without its variable `[N]` part.
fn base_name(name: &str) -> &str {
    let digit = |i: usize| name.as_bytes().get(i).is_some_and(u8::is_ascii_digit);
    match name.find('[') {
        Some(i) if digit(i + 1) => name.get(..i).unwrap_or(name),
        _ => name,
    }
}

struct Trace<'a> {
    text: &'a str,
    root_function: &'a str,
}

fn render(sink: &mut Sink, s: &Snapshot, c: &Crash<'_>, trace: Option<&Trace<'_>>) -> fmt::Result {
    sink.write_str(&s.head)?;
    sink.write_str("[")?;
    for (i, name) in (s.exit_reason | c.reason).names().enumerate() {
        write!(sink, "{}\"{name}\"", if i > 0 { "," } else { "" })?;
    }
    sink.write_str("]")?;
    sink.write_str(&s.middle)?;

    let thread = match (s.thread.as_str(), cut(base_name(c.thread_name), SHORT_MAX)) {
        ("", "") => "NO_NAME",
        ("", name) => name,
        (name, _) => name,
    };
    let thread_id = if s.thread_id != 0 {
        s.thread_id
    } else {
        c.thread_id
    };
    let job = if s.worker_job_id != 0 {
        s.worker_job_id
    } else {
        c.worker_job_id
    };
    sink.write_str(",\"thread\":\"")?;
    Escaped(sink).write_str(thread)?;
    write!(sink, "\",\"thread_id\":{thread_id},\"worker_job_id\":{job}")?;

    sink.write_str(",\"function\":\"")?;
    let root = trace.map_or("", |t| cut(t.root_function, SHORT_MAX));
    if !s.function.is_empty() && !s.function.starts_with("thread:") {
        Escaped(sink).write_str(&s.function)?;
    } else if !root.is_empty() {
        Escaped(sink).write_str(root)?;
    } else {
        sink.write_str("thread:")?;
        Escaped(sink).write_str(thread)?;
        write!(sink, ":{job}")?;
    }

    sink.write_str("\",\"signal_code\":\"")?;
    match c.signal {
        Some(signal) => write!(Escaped(sink), "{signal}")?,
        None => Escaped(sink).write_str(&s.signal_code)?,
    }
    sink.write_str("\",\"fault_address\":\"")?;
    if c.fault_address != 0 {
        write!(sink, "0x{:X}", c.fault_address)?;
    } else {
        Escaped(sink).write_str(&s.fault_address)?;
    }

    sink.write_str("\",\"stack_trace\":\"")?;
    let text = match trace {
        Some(t) if !t.text.is_empty() => cut(t.text, TRACE_MAX),
        _ if !s.stack_trace.is_empty() => &s.stack_trace,
        _ if !s.has_backend => NO_BACKEND,
        _ if c.will_capture_stack_trace => WILL_CAPTURE,
        _ => NOT_SAFE,
    };
    Escaped(sink).write_str(text)?;
    sink.write_str("\"}}\n")
}

struct Target {
    temp: CString,
    path: CString,
}

/// How far the thread that records the crash is.
const WRITING: u8 = 0;
/// The record is on disk; a stack trace may still be added.
const SAVED: u8 = 1;
const FINISHED: u8 = 2;
const FAILED: u8 = 3;

/// How long the handler waits for a save that is renaming its file. A rename takes microseconds.
const SAVER_WAIT_MS: u32 = 1000;
/// How long a second crashing thread waits for the first: a sync on a slow disk and a stack trace.
const OTHER_WAIT_MS: u32 = 5000;
const TICK_MS: u8 = 10;

/// Waits for `done`, at most about `ms`. Async-signal-safe.
fn wait_for(ms: u32, done: impl Fn() -> bool) {
    for _ in 0..ms / u32::from(TICK_MS) {
        if done() {
            return;
        }
        // with nothing to watch it is a sleep, one that a handler may call
        let _ = poll(&mut [], PollTimeout::from(TICK_MS));
    }
}

/// Opens the temporary file: a regular file left by an interrupted save is reused if it has no other name, an absent
/// one is created, and nothing else is opened, so that a FIFO cannot block the handler. Async-signal-safe.
fn open_temp(path: &CStr, mode: Mode) -> Option<OwnedFd> {
    let regular = |s: &FileStat| {
        SFlag::from_bits_truncate(s.st_mode) & SFlag::S_IFMT == SFlag::S_IFREG && s.st_nlink == 1
    };
    let before = match lstat(path) {
        Ok(found) if regular(&found) => Some(found),
        Err(Errno::ENOENT) => None,
        _ => return None,
    };
    let mut flags = OFlag::O_WRONLY | OFlag::O_NONBLOCK | OFlag::O_NOFOLLOW;
    if before.is_none() {
        flags |= OFlag::O_CREAT | OFlag::O_EXCL;
    }
    let fd = open(path, flags, mode).ok()?;
    let after = fstat(&fd).ok()?;
    let replaced = before.is_some_and(|b| (b.st_dev, b.st_ino) != (after.st_dev, after.st_ino));
    if !regular(&after) || replaced {
        return None;
    }
    if before.is_some() {
        ftruncate(&fd, 0).ok()?;
    }
    Some(fd)
}

/// What [`CrashWriter::record`] tells the handler.
pub enum Recorded<'a> {
    /// This call saved the crash. Add the stack trace if there is one, drop the record, raise the signal.
    Saved(CrashRecord<'a>),
    /// The crash is on disk, saved by the first call. Raise the signal.
    Done,
    /// No record could be saved, or the first call did not finish in time. Raise the signal.
    Failed,
}

/// Writes the status after a crash, from a signal handler or an allocation failure hook.
///
/// The daemon must:
/// 1. get it from [`crate::Session::crash_writer`] before it installs the handlers, and keep it where they can
///    reach it, such as a `static OnceLock`;
/// 2. in the handler, fill a [`Crash`] from values that need no allocation or lock (`siginfo`, the cached thread
///    id and name), and call [`CrashWriter::record`];
/// 3. on [`Recorded::Saved`], optionally capture a stack trace into a buffer prepared earlier and give it to
///    [`CrashRecord::stack_trace`], then drop the record;
/// 4. whatever the answer, restore the default action and raise the signal again. Not before step 3 is over, and
///    so not with `SA_RESETHAND`: the death of the process ends the write of another thread.
///
/// Only the first call records. A call of another thread waits, for at most 5 seconds, until the first has
/// dropped its record, so that it does not kill the process before. A call of the same thread, from a signal that
/// interrupted its own handler, returns at once.
///
/// It runs on any thread. Its frames are small; a few KiB of alternate signal stack are enough, but a stack trace
/// capture may need much more.
///
/// An allocation failure hook calls it with [`ExitReason::OUT_OF_MEMORY`] and no signal.
pub struct CrashWriter {
    targets: Vec<Target>,
    slot: Slot<Snapshot>,
    crashed: AtomicBool,
    /// The saves of the session that are renaming their file now.
    saving: AtomicUsize,
    /// The thread id of the first crash.
    owner: AtomicU64,
    state: AtomicU8,
}

impl CrashWriter {
    pub(crate) fn new(locations: &Locations) -> Self {
        let c_string = |bytes: &[u8]| CString::new(bytes).ok();
        let targets = locations
            .all()
            .filter_map(|dir| {
                let path = dir.join(STATUS_FILENAME);
                let mut temp = path.clone().into_os_string();
                temp.push("-crash");
                Some(Target {
                    temp: c_string(temp.as_bytes())?,
                    path: c_string(path.as_os_str().as_bytes())?,
                })
            })
            .collect();
        Self {
            targets,
            slot: Slot::new(),
            crashed: AtomicBool::new(false),
            saving: AtomicUsize::new(0),
            owner: AtomicU64::new(0),
            state: AtomicU8::new(WRITING),
        }
    }

    pub(crate) fn publish(&self, status: &Status) {
        if let Some(snapshot) = Snapshot::of(status) {
            self.slot.put(snapshot);
        }
    }

    pub(crate) fn has_crashed(&self) -> bool {
        self.crashed.load(Ordering::SeqCst)
    }

    /// Runs `replace`, which renames or removes files that may hold the crash record, unless a crash has been
    /// recorded. A crash that comes meanwhile waits for it, so that its record is written last.
    pub(crate) fn unless_crashed<T>(&self, replace: impl FnOnce() -> T) -> Option<T> {
        // SeqCst here and in record(): either this sees the crash, or the crash sees this save
        self.saving.fetch_add(1, Ordering::SeqCst);
        let result = (!self.has_crashed()).then(replace);
        self.saving.fetch_sub(1, Ordering::SeqCst);
        result
    }

    /// Adds the crash to the last published status and saves it. Async-signal-safe; it may change `errno`.
    pub fn record<'a>(&'a self, crash: &Crash<'a>) -> Recorded<'a> {
        if self.crashed.swap(true, Ordering::SeqCst) {
            return self.follow(crash.thread_id);
        }
        self.owner.store(crash.thread_id, Ordering::Release);
        // bounded: the interrupted save may be one of this thread
        wait_for(SAVER_WAIT_MS, || self.saving.load(Ordering::SeqCst) == 0);
        let saved = self
            .slot
            .take()
            .filter(|snapshot| self.write(snapshot, crash, None));
        let Some(snapshot) = saved else {
            self.state.store(FAILED, Ordering::Release);
            return Recorded::Failed;
        };
        self.state.store(SAVED, Ordering::Release);
        Recorded::Saved(CrashRecord {
            writer: self,
            snapshot,
            crash: *crash,
        })
    }

    /// The answer to every call after the first.
    fn follow<'a>(&self, thread_id: u64) -> Recorded<'a> {
        let state = || self.state.load(Ordering::Acquire);
        // the first thread would wait for itself
        if thread_id == 0 || self.owner.load(Ordering::Acquire) != thread_id {
            wait_for(OTHER_WAIT_MS, || matches!(state(), FINISHED | FAILED));
        }
        match state() {
            SAVED | FINISHED => Recorded::Done,
            _ => Recorded::Failed,
        }
    }

    /// Whether one of the locations took it.
    fn write(&self, snapshot: &Snapshot, crash: &Crash<'_>, trace: Option<&Trace<'_>>) -> bool {
        let mode = Mode::from_bits_truncate(0o664);
        for target in &self.targets {
            let Some(fd) = open_temp(&target.temp, mode) else {
                continue;
            };
            let mut sink = Sink { fd, failed: false };
            if render(&mut sink, snapshot, crash, trace).is_err() || sink.failed {
                continue;
            }
            // readable by the group whatever the umask is, and an unsynced file is better than none
            let _ = fchmod(&sink.fd, mode);
            let _ = fsync(sink.fd.as_fd());
            drop(sink);
            let renamed = renameat(
                AT_FDCWD,
                target.temp.as_c_str(),
                AT_FDCWD,
                target.path.as_c_str(),
            );
            if renamed.is_ok() {
                return true;
            }
        }
        false
    }
}

/// The saved crash, to which a stack trace can still be added. Dropping it lets the other crashing threads go.
pub struct CrashRecord<'a> {
    writer: &'a CrashWriter,
    snapshot: &'static Snapshot,
    crash: Crash<'a>,
}

impl CrashRecord<'_> {
    /// Whether the status has no stack trace yet: that of a fatal error stays when an abort follows it.
    pub fn wants_stack_trace(&self) -> bool {
        self.snapshot.stack_trace.is_empty()
    }

    /// Saves again with the captured stack trace and the first function of the daemon in it (empty when unknown).
    /// Async-signal-safe.
    pub fn stack_trace(&self, trace: &str, root_function: &str) {
        let trace = Trace {
            text: trace,
            root_function,
        };
        // on a failure the record without the trace stays
        self.writer.write(self.snapshot, &self.crash, Some(&trace));
    }
}

impl Drop for CrashRecord<'_> {
    fn drop(&mut self) {
        self.writer.state.store(FINISHED, Ordering::Release);
    }
}

/// Whether the status can still take a stack trace: it has none, or only a note.
pub(crate) fn trace_is_empty(status: &Status) -> bool {
    status.fatal.stack_trace.is_empty() || status.fatal.stack_trace.starts_with(INFO_PREFIX)
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use super::*;

    #[test]
    fn a_temporary_file_with_another_name_is_not_emptied() {
        let dir = tempfile::tempdir().unwrap();
        let (file, temp) = (dir.path().join("file"), dir.path().join("temp"));
        std::fs::write(&file, "keep").unwrap();
        std::fs::hard_link(&file, &temp).unwrap();
        let path = CString::new(temp.as_os_str().as_bytes()).unwrap();
        assert!(open_temp(&path, Mode::S_IRUSR).is_none());
        assert_eq!(std::fs::read_to_string(&file).unwrap(), "keep");
        // the one name that is left is reused
        std::fs::remove_file(&file).unwrap();
        assert!(open_temp(&path, Mode::S_IRUSR).is_some());
        assert_eq!(std::fs::read_to_string(&temp).unwrap(), "");
    }

    #[test]
    fn a_crash_is_written_after_a_save_that_is_renaming() {
        let dir = tempfile::tempdir().unwrap();
        let locations = Locations {
            primary: dir.path().to_owned(),
            fallbacks: Vec::new(),
            user: 0,
        };
        let writer = CrashWriter::new(&locations);
        writer.publish(&Status::default());
        let file = dir.path().join(STATUS_FILENAME);
        let crash = Crash {
            reason: ExitReason::SIGSEGV,
            signal: None,
            fault_address: 0,
            thread_id: 1,
            thread_name: "",
            worker_job_id: 0,
            will_capture_stack_trace: false,
        };

        std::thread::scope(|scope| {
            let handler = writer.unless_crashed(|| {
                let handler = scope.spawn(|| drop(writer.record(&crash)));
                std::thread::sleep(Duration::from_millis(100));
                assert!(!file.exists(), "the crash did not wait");
                std::fs::write(&file, "the save").unwrap();
                handler
            });
            handler.unwrap().join().unwrap();
        });
        let text = std::fs::read_to_string(&file).unwrap();
        assert!(text.contains("signal-segmentation-fault"), "{text}");
        assert!(writer.unless_crashed(|| ()).is_none());
    }
}
