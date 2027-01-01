// SPDX-License-Identifier: GPL-3.0-or-later
//! Crashes of a child process, in every way that a daemon can die of, and what the next start then reads. The child is
//! this test program again.

use std::alloc::{GlobalAlloc, Layout};
use std::cell::Cell;
use std::hint::black_box;
use std::os::unix::process::ExitStatusExt;
use std::path::Path;
use std::process::Command;
use std::sync::atomic::{AtomicBool, AtomicU8, Ordering};
use std::time::{Duration, Instant};

use nd_status_file::{HostId, Identity, Locations, Session, Status};

use crate::status::tests::status_in;

const KIND: &str = "NETDATA_TEST_CRASH";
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

/// The allocator of the daemon behind one lock, as the arenas of glibc have: a handler that allocates after a crash
/// inside it hangs.
struct Locked(AtomicBool);

#[global_allocator]
static ALLOCATOR: Locked = Locked(AtomicBool::new(false));

// SAFETY: every call is that of the inner allocator, one at a time.
unsafe impl GlobalAlloc for Locked {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        while self.0.swap(true, Ordering::Acquire) {
            std::hint::spin_loop();
        }
        if CRASH_IN_ALLOC.get() {
            read_invalid();
        }
        // SAFETY: as the caller promises.
        let pointer = unsafe { INNER.alloc(layout) };
        self.0.store(false, Ordering::Release);
        pointer
    }

    unsafe fn dealloc(&self, pointer: *mut u8, layout: Layout) {
        while self.0.swap(true, Ordering::Acquire) {
            std::hint::spin_loop();
        }
        // SAFETY: as the caller promises.
        unsafe { INNER.dealloc(pointer, layout) };
        self.0.store(false, Ordering::Release);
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

/// Does nothing unless a test runs it as the process that dies.
#[test]
fn child() {
    let (Some(kind), Some(dir)) = (std::env::var_os(KIND), std::env::var_os(DIRECTORY)) else {
        return;
    };
    let status = status_in(Path::new(&dir));
    status.running();
    status.watch_crashes();
    let kind = kind.to_string_lossy().into_owned();
    std::thread::Builder::new()
        .name("CRASHER".to_owned())
        .spawn(move || crash(&kind))
        .map(|thread| thread.join())
        .ok();
}

/// Runs a child that dies, and gives the signal that killed it, what it saved, and what the next start makes of it.
fn run(kind: &str) -> (i32, Status, Status) {
    let dir = tempfile::tempdir().unwrap();
    let started = Instant::now();
    let mut process = Command::new(std::env::current_exe().unwrap())
        .args([
            "unix::crashes::child",
            "--exact",
            "--test-threads=1",
            "--nocapture",
        ])
        .env(KIND, kind)
        .env(DIRECTORY, dir.path())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .spawn()
        .unwrap();
    let ended = loop {
        if let Some(ended) = process.try_wait().unwrap() {
            break ended;
        }
        if started.elapsed() > Duration::from_secs(60) {
            process.kill().unwrap();
            panic!("{kind}: the crashed process did not end");
        }
        std::thread::sleep(Duration::from_millis(5));
    };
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
    let signal = ended.signal().unwrap_or(0);
    (signal, saved, next.last().clone())
}

/// The record that every crash must leave, and its trace with names.
fn check(kind: &str, signal: i32, expected: i32, saved: &Status, named: &Status, frame: &str) {
    let trace = &saved.fatal.stack_trace;
    assert_eq!(signal, expected, "{kind}: {trace}");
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
        let started = Instant::now();
        let (signal, saved, named) = run(kind);
        check(kind, signal, expected, &saved, &named, frame);
        // the watchdog did not have to help
        assert!(started.elapsed() < Duration::from_secs(8), "{kind}");
    }
}

// the allocator of glibc aborts or ignores this in its own ways
#[cfg(target_env = "musl")]
#[test]
fn a_crash_inside_mimalloc_leaves_a_record() {
    let (signal, saved, named) = run("in mimalloc");
    let trace = &named.fatal.stack_trace;
    assert_eq!(signal, libc::SIGSEGV, "{trace}");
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
        let (signal, saved, _) = run(kind);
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
        let (signal, saved, _) = run("two threads");
        assert_eq!(signal, libc::SIGSEGV);
        assert!(
            saved.fatal.stack_trace.starts_with("#0 "),
            "{}",
            saved.fatal.stack_trace
        );
    }
}

#[test]
#[ignore = "takes a while: run it for a change of the handlers"]
fn many_crashes_leave_no_hang_and_no_damaged_file() {
    let kinds = [
        "null",
        "abort",
        "stack overflow",
        "in the allocator",
        "two threads",
    ];
    for i in 0..200 {
        let kind = kinds[i % kinds.len()];
        let (signal, saved, _) = run(kind);
        assert_ne!(signal, 0, "{i} {kind}");
        assert!(
            saved.fatal.stack_trace.starts_with("#0 "),
            "{i} {kind}: {}",
            saved.fatal.stack_trace
        );
    }
}
