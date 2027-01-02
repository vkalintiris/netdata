// SPDX-License-Identifier: GPL-3.0-or-later
//! Crashes of a child process, in every way that a daemon can die of, and what the next start then reads. The child is
//! this test program again. They are unit tests because [`fault_in_handler`] is called from inside the handler.

use std::alloc::{GlobalAlloc, Layout};
use std::cell::Cell;
use std::hint::black_box;
use std::io::Read;
use std::os::unix::process::ExitStatusExt;
use std::path::Path;
use std::process::Stdio;
use std::sync::atomic::{AtomicBool, AtomicU8, Ordering};
use std::time::Duration;

use nd_status_file::{HostId, Identity, Locations, Session, Status};

use nd_test::{ThisTest, this_test};

use crate::status::tests::status_in;

const DIRECTORY: &str = "NETDATA_TEST_CRASH_DIR";

thread_local! {
    /// The next allocation of this thread crashes while it holds the lock of the allocator.
    static CRASH_IN_ALLOC: Cell<bool> = const { Cell::new(false) };
}

// the allocator of the daemon, see `main.rs`
#[cfg(not(target_env = "musl"))]
use std::alloc::System as INNER;
#[cfg(target_env = "musl")]
const INNER: mimalloc::MiMalloc = mimalloc::MiMalloc;

/// The allocator of the daemon. In a child that is to die it is behind one lock, as the arenas of glibc are: a handler that
/// allocates after a crash inside it hangs. All unit tests of this crate have it, the others without the lock.
struct Locked {
    is_on: AtomicBool,
    is_held: AtomicBool,
}

#[global_allocator]
static ALLOCATOR: Locked = Locked {
    is_on: AtomicBool::new(false),
    is_held: AtomicBool::new(false),
};

impl Locked {
    fn hold<T>(&self, work: impl FnOnce() -> T) -> T {
        if !self.is_on.load(Ordering::Relaxed) {
            return work();
        }
        while self.is_held.swap(true, Ordering::Acquire) {
            std::hint::spin_loop();
        }
        let done = work();
        self.is_held.store(false, Ordering::Release);
        done
    }
}

// SAFETY: every call is that of the inner allocator.
unsafe impl GlobalAlloc for Locked {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        self.hold(|| {
            if CRASH_IN_ALLOC.get() {
                read_invalid();
            }
            // SAFETY: as the caller promises.
            unsafe { INNER.alloc(layout) }
        })
    }

    unsafe fn dealloc(&self, pointer: *mut u8, layout: Layout) {
        // SAFETY: as the caller promises.
        self.hold(|| unsafe { INNER.dealloc(pointer, layout) });
    }
}

// an address that is not mapped, and aligned: a null pointer is caught before it is read
#[inline(never)]
#[allow(clippy::manual_dangling_ptr)]
fn read_invalid() {
    // SAFETY: none; the test wants the crash.
    black_box(unsafe { std::ptr::read_volatile(black_box(8 as *const u64)) });
}

/// How compilers end a program that went wrong.
#[cfg(target_os = "macos")]
#[inline(never)]
fn trap() {
    // SAFETY: none; the test wants the crash.
    unsafe { std::arch::asm!("brk #1") };
}

#[cfg(target_os = "macos")]
#[inline(never)]
fn illegal_instruction() {
    // SAFETY: none; the test wants the crash.
    unsafe { std::arch::asm!("udf #0") };
}

/// What the handler does before it walks the stack: nothing, crash or hang.
static IN_HANDLER: AtomicU8 = AtomicU8::new(0);
const CRASH: u8 = 1;
const HANG: u8 = 2;

pub(crate) fn fault_in_handler() {
    match IN_HANDLER.load(Ordering::Relaxed) {
        CRASH => read_invalid(),
        HANG => loop {
            std::thread::sleep(Duration::from_secs(1));
        },
        _ => {}
    }
}

#[inline(never)]
#[allow(unconditional_recursion)]
fn recurse(depth: u64) -> u64 {
    let local = black_box([depth; 32]);
    recurse(depth + 1) + local[0]
}

#[inline(never)]
fn crash(kind: &str) {
    match kind {
        "null" => read_invalid(),
        "abort" => std::process::abort(),
        "stack overflow" => {
            black_box(recurse(0));
        }
        #[cfg(target_os = "macos")]
        "trap" => trap(),
        #[cfg(target_os = "macos")]
        "illegal instruction" => illegal_instruction(),
        // the processor divides by zero without a fault
        #[cfg(target_os = "macos")]
        "arithmetic" => {
            let _ = nix::sys::signal::raise(nix::sys::signal::Signal::SIGFPE);
        }
        "in the allocator" => {
            CRASH_IN_ALLOC.set(true);
            black_box(Vec::<u8>::with_capacity(black_box(100)));
        }
        "in mimalloc" => corrupt_heap(),
        "crash in the handler" => {
            IN_HANDLER.store(CRASH, Ordering::Relaxed);
            read_invalid();
        }
        "crash in the handler of an abort" => {
            IN_HANDLER.store(CRASH, Ordering::Relaxed);
            std::process::abort();
        }
        "hang in the handler" => {
            IN_HANDLER.store(HANG, Ordering::Relaxed);
            std::process::abort();
        }
        "two threads" => {
            let start = std::sync::Barrier::new(2);
            std::thread::scope(|scope| {
                for _ in 0..2 {
                    scope.spawn(|| {
                        start.wait();
                        read_invalid();
                    });
                }
            });
        }
        _ => {}
    }
}

/// A write to freed memory, which mimalloc later reads as its list of free blocks: the fault is inside it.
#[inline(never)]
fn corrupt_heap() {
    let block = Box::into_raw(Box::new([0_u64; 8]));
    // SAFETY: none; the test wants the crash.
    unsafe {
        drop(Box::from_raw(block));
        std::ptr::write_volatile(block.cast::<u64>(), 8);
    }
    for _ in 0..100_000 {
        std::mem::forget(black_box(Box::new([0_u64; 8])));
    }
}

/// What a crash left.
struct Crashed {
    signal: i32,
    /// What the child wrote to stderr.
    said: String,
    saved: Status,
    /// What the next start makes of it: the trace has names.
    named: Status,
}

/// Starts `test` again as a child that dies in the way of `kind`. The child does not come back from here.
fn run(test: &ThisTest, kind: &str) -> Crashed {
    if let Some(kind) = nd_test::part() {
        die(&kind);
    }
    let dir = tempfile::tempdir().unwrap();
    let mut command = test.as_part(kind);
    command
        .env(DIRECTORY, dir.path())
        .stdout(Stdio::null())
        .stderr(Stdio::piped());
    let mut process = nd_test::Running::start(&mut command);
    let mut stderr = process.stderr.take().unwrap();
    let ended = process.end();
    let mut said = String::new();
    stderr.read_to_string(&mut said).unwrap();
    let saved = std::fs::read(dir.path().join("lib/status-netdata.json")).unwrap();
    let saved = Status::parse(&saved).expect("a whole status file");
    let mut next = Session::start(
        Locations::new(
            dir.path().join("lib"),
            dir.path().join("cache"),
            nix::unistd::geteuid().as_raw(),
        ),
        Identity {
            version: "test".to_owned(),
            install_type: String::new(),
            sentry_available: false,
            stack_traces: "test".to_owned(),
            boot_id: [1; 16],
            machine_id: [2; 16],
            hardware: nd_sys::Hardware::new(""),
        },
        HostId {
            id: [3; 16],
            since_ut: 0,
        },
    );
    next.check_last_exit();
    Crashed {
        signal: ended.signal().unwrap_or(0),
        said,
        saved,
        named: next.last().clone(),
    }
}

fn die(kind: &str) -> ! {
    let dir = std::env::var_os(DIRECTORY).unwrap();
    let status = status_in(Path::new(&dir));
    status.running();
    status.watch_crashes();
    ALLOCATOR.is_on.store(true, Ordering::Relaxed);
    std::thread::scope(|scope| {
        let crasher = std::thread::Builder::new().name("CRASHER".to_owned());
        let _ = crasher.spawn_scoped(scope, || crash(kind));
    });
    nd_sys::exit_now(0)
}

/// The record that every crash must leave, and its trace with names.
fn check(kind: &str, crashed: &Crashed, expected: i32, frame: &str) {
    let Crashed { saved, named, .. } = crashed;
    let trace = &saved.fatal.stack_trace;
    assert_eq!(crashed.signal, expected, "{kind}: {trace}");
    // the last thing that the handler does, so the watchdog did not have to help
    let said = &crashed.said;
    assert!(said.contains("netdata dies of SIG"), "{kind}: {said}");
    assert!(saved.fatal.signal_code.starts_with("SIG"), "{kind}");
    // an abort is sent by the process itself: it has no address of a fault
    let address = match kind {
        "abort" | "arithmetic" => "",
        "stack overflow" | "trap" | "illegal instruction" => &saved.fatal.fault_address,
        _ => "0x8",
    };
    assert_eq!(saved.fatal.fault_address, address, "{kind}");
    assert_eq!(saved.fatal.thread, "CRASHER", "{kind}");
    assert!(trace.starts_with("#0 "), "{kind}: {trace}");
    assert!(trace.contains("\nbuild-id netdata "), "{kind}: {trace}");
    let trace = &named.fatal.stack_trace;
    // musl has no unwind tables: a signal that finds the thread inside it gives that one frame
    if cfg!(target_env = "musl") && kind == "abort" {
        return;
    }
    // builds with line tables only have names without the module
    let is_frame = |line: &str| {
        let name = line.split(" [").next().unwrap_or_default();
        name.rsplit([' ', ':']).next() == Some(frame)
    };
    assert!(trace.lines().any(is_frame), "{kind}: {trace}");
    assert!(
        !named.fatal.function.starts_with("thread:"),
        "{kind}: {}",
        named.fatal.function
    );
    if std::env::var_os("NETDATA_TEST_SHOW").is_some() {
        println!("--- {kind}: {}\n{trace}", named.fatal.function);
    }
}

#[test]
fn a_crash_leaves_the_stack_of_the_thread_at_fault() {
    // the guard page of a thread is mapped there, without rights
    let of_overflow = if cfg!(target_os = "macos") {
        libc::SIGBUS
    } else {
        libc::SIGSEGV
    };
    for (kind, expected, frame) in [
        ("null", libc::SIGSEGV, "read_invalid"),
        ("abort", libc::SIGABRT, "crash"),
        ("stack overflow", of_overflow, "recurse"),
        ("in the allocator", libc::SIGSEGV, "read_invalid"),
        #[cfg(target_os = "macos")]
        ("trap", libc::SIGTRAP, "trap"),
        #[cfg(target_os = "macos")]
        ("illegal instruction", libc::SIGILL, "illegal_instruction"),
        #[cfg(target_os = "macos")]
        ("arithmetic", libc::SIGFPE, "raise"),
    ] {
        check(kind, &run(&this_test!(), kind), expected, frame);
    }
}

// the allocator of glibc aborts or ignores this in its own ways
#[cfg(target_env = "musl")]
#[test]
fn a_crash_inside_mimalloc_leaves_a_record() {
    let crashed = run(&this_test!(), "in mimalloc");
    let Crashed {
        signal,
        saved,
        named,
        ..
    } = &crashed;
    let trace = &named.fatal.stack_trace;
    assert_eq!(*signal, libc::SIGSEGV, "{trace}");
    assert_eq!(saved.fatal.fault_address, "0x8");
    assert_eq!(saved.fatal.thread, "CRASHER");
    assert!(trace.starts_with("#0 "), "{trace}");
    if std::env::var_os("NETDATA_TEST_SHOW").is_some() {
        println!("--- in mimalloc: {}\n{trace}", named.fatal.function);
    }
}

#[test]
fn a_second_crash_ends_the_process_with_the_first_signal() {
    for (kind, expected) in [
        ("crash in the handler", libc::SIGSEGV),
        ("crash in the handler of an abort", libc::SIGABRT),
        ("hang in the handler", libc::SIGABRT),
    ] {
        let Crashed { signal, saved, .. } = run(&this_test!(), kind);
        assert_eq!(signal, expected, "{kind}");
        // saved before anything that could fail
        assert!(
            saved
                .fatal
                .stack_trace
                .starts_with("info: will now attempt"),
            "{kind}"
        );
        assert!(saved.fatal.signal_code.starts_with("SIG"), "{kind}");
    }
}

#[test]
fn threads_that_crash_together_leave_one_record() {
    for _ in 0..20 {
        let Crashed { signal, saved, .. } = run(&this_test!(), "two threads");
        assert_eq!(signal, libc::SIGSEGV);
        assert!(
            saved.fatal.stack_trace.starts_with("#0 "),
            "{}",
            saved.fatal.stack_trace
        );
    }
}
