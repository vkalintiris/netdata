// SPDX-License-Identifier: GPL-3.0-or-later
//! Crashes of a child process on Windows, in every way that a daemon can die of, and what the next start then reads. The
//! child is a test again, in a process of its own.

use std::hint::black_box;
use std::path::Path;
use std::time::{Duration, Instant};

use nd_status_file::*;
use nd_test::ThisTest;
use windows_sys::Win32::System::Memory::{GetProcessHeap, HeapLock};

use crate::support;

const DIRECTORY: &str = "NETDATA_TEST_CRASH_DIR";

fn start(root: &Path) -> Session {
    // makes the directories
    support::locations(root);
    let locations = Locations::new(root.join("lib"), root.join("cache"), root);
    Session::start(locations, support::identity(), HostId::default())
}

// an address that is not mapped, and aligned: a null pointer is caught before it is read
#[inline(never)]
#[allow(clippy::manual_dangling_ptr)]
fn read_invalid() {
    // SAFETY: none; the test wants the crash.
    black_box(unsafe { std::ptr::read_volatile(black_box(8 as *const u64)) });
}

#[inline(never)]
fn write_constant() {
    static CONSTANT: u64 = 5;
    // SAFETY: none; the test wants the crash.
    unsafe { std::ptr::write_volatile(black_box(&raw const CONSTANT).cast_mut(), 1) };
}

#[inline(never)]
#[allow(unconditional_recursion)]
fn recurse(depth: u64) -> u64 {
    let local = black_box([depth; 32]);
    recurse(depth + 1) + local[0]
}

/// What a library has while it is loaded and unloaded.
fn take_loader_lock() {
    #[link(name = "ntdll", kind = "raw-dylib")]
    unsafe extern "system" {
        fn LdrLockLoaderLock(flags: u32, state: *mut u32, cookie: *mut usize) -> i32;
    }
    let (mut state, mut cookie) = (0, 0);
    // SAFETY: there is room for both answers, and the process ends with the lock.
    let status = unsafe { LdrLockLoaderLock(0, &raw mut state, &raw mut cookie) };
    assert_eq!(status, 0);
}

fn at_once(crash: fn()) {
    let start = std::sync::Barrier::new(2);
    std::thread::scope(|scope| {
        for _ in 0..2 {
            scope.spawn(|| {
                start.wait();
                crash();
            });
        }
    });
}

extern "C" fn cannot_unwind() {
    panic!("the first panic");
}

fn crash(kind: &str) {
    match kind {
        "bad address" => read_invalid(),
        "protected address" => write_constant(),
        "bad instruction" => {
            // SAFETY: none; the test wants the crash.
            unsafe { std::arch::asm!("ud2") };
        }
        "bad call" => {
            // SAFETY: none; the test wants the crash.
            let function: extern "C" fn() = unsafe { std::mem::transmute(black_box(0x10_usize)) };
            function();
        }
        "full stack" => {
            black_box(recurse(0));
        }
        "locked heap" => {
            // SAFETY: the process ends with the lock.
            unsafe { HeapLock(GetProcessHeap()) };
            read_invalid();
        }
        "loader lock" => {
            take_loader_lock();
            read_invalid();
        }
        "loader lock of another thread" => {
            let (tell, told) = std::sync::mpsc::channel();
            std::thread::spawn(move || {
                take_loader_lock();
                tell.send(()).unwrap();
                std::thread::sleep(Duration::from_secs(3600));
            });
            told.recv().unwrap();
            read_invalid();
        }
        "two threads" => at_once(read_invalid),
        "two aborts" => at_once(|| windows::abort()),
        "last word that crashes" | "last word that hangs" => read_invalid(),
        "abort" => windows::abort(),
        "panic that cannot unwind" => cannot_unwind(),
        "panic" => panic!("a part is broken"),
        "abort of Rust" => std::process::abort(),
        _ => panic!("unknown crash {kind}"),
    }
}

/// What the other process does.
fn run_until_the_crash(kind: String) {
    let root = std::env::var_os(DIRECTORY).unwrap();
    let mut session = start(Path::new(&root));
    let now = Runtime {
        now_ut: 1_800_000_000_000_000,
        ..Runtime::default()
    };
    assert!(session.update(Some(DaemonStatus::Running), &now));
    let last_word = kind.clone();
    windows::watch_crashes(session.crash_writer(), move |_| match last_word.as_str() {
        "last word that crashes" => read_invalid(),
        "last word that hangs" => std::thread::sleep(Duration::from_secs(3600)),
        _ => {}
    })
    .unwrap();
    let (tell, told) = std::sync::mpsc::channel();
    std::panic::set_hook(Box::new(move |panic| {
        if windows::ends_in_abort(panic) {
            windows::abort();
        }
        let _ = tell.send((panic.to_string(), trace::here()));
    }));
    let crashing = std::thread::Builder::new()
        .name("WORKER[3]".to_owned())
        .spawn(move || crash(&kind));
    if crashing.unwrap().join().is_err() {
        // as the daemon does it: recorded first, because this abort leaves nothing
        let (message, trace) = told.recv().unwrap();
        session.fatal(&Fatal {
            filename: "crashes.rs",
            message: &message,
            thread_name: "WORKER[3]",
            ..Fatal::default()
        });
        session.stack_trace(&trace, trace::root_function(&trace));
        std::process::abort();
    }
}

/// How the other process of `test` ended, and what the next start says about it.
fn run(test: &ThisTest, kind: &str) -> (u32, LastExit, Status) {
    let dir = tempfile::tempdir().unwrap();
    let started = Instant::now();
    let output = test
        .as_part(kind)
        .arg("--test-threads=1")
        .env(DIRECTORY, dir.path())
        .output()
        .unwrap();
    let took = started.elapsed();
    let code = output.status.code().unwrap().cast_unsigned();
    let left: Vec<_> = std::fs::read_dir(dir.path().join("lib"))
        .unwrap()
        .map(|entry| entry.unwrap().file_name())
        .collect();
    assert_eq!(left, [STATUS_FILENAME], "{kind}");
    let mut session = start(dir.path());
    let exit = session.check_last_exit();
    println!(
        "--- {kind}: code {code:#X}, {took:?}, {}\n{:#?}\n{}",
        exit.exit.cause,
        session.last().fatal,
        session.last().fatal.stack_trace
    );
    // most of it is Windows, which looks for somebody who wants a report
    assert!(took < Duration::from_secs(120), "{kind} took {took:?}");
    let last = session.last().clone();
    (code, exit, last)
}

#[test]
fn every_crash_is_named_at_the_next_start() {
    if let Some(kind) = nd_test::part() {
        return run_until_the_crash(kind);
    }
    const VIOLATION: u32 = 0xC000_0005;
    let this_test = nd_test::this_test!();
    for (kind, code, signal, reason) in [
        (
            "bad address",
            VIOLATION,
            "SIGSEGV/SEGV_MAPERR",
            ExitReason::SIGSEGV,
        ),
        (
            "protected address",
            VIOLATION,
            "SIGSEGV/SEGV_ACCERR",
            ExitReason::SIGSEGV,
        ),
        (
            "bad instruction",
            0xC000_001D,
            "SIGILL/ILL_ILLOPC",
            ExitReason::SIGILL,
        ),
        (
            "bad call",
            VIOLATION,
            "SIGSEGV/SEGV_MAPERR",
            ExitReason::SIGSEGV,
        ),
        (
            "full stack",
            0xC000_00FD,
            "SIGSEGV/SEGV_ACCERR",
            ExitReason::SIGSEGV,
        ),
        (
            "locked heap",
            VIOLATION,
            "SIGSEGV/SEGV_MAPERR",
            ExitReason::SIGSEGV,
        ),
        (
            "two threads",
            VIOLATION,
            "SIGSEGV/SEGV_MAPERR",
            ExitReason::SIGSEGV,
        ),
        (
            "loader lock",
            VIOLATION,
            "SIGSEGV/SEGV_MAPERR",
            ExitReason::SIGSEGV,
        ),
        (
            "loader lock of another thread",
            VIOLATION,
            "SIGSEGV/SEGV_MAPERR",
            ExitReason::SIGSEGV,
        ),
        (
            "last word that crashes",
            VIOLATION,
            "SIGSEGV/SEGV_MAPERR",
            ExitReason::SIGSEGV,
        ),
        (
            "last word that hangs",
            VIOLATION,
            "SIGSEGV/SEGV_MAPERR",
            ExitReason::SIGSEGV,
        ),
        (
            "two aborts",
            0xC000_0409,
            "SIGABRT/SI_TKILL",
            ExitReason::SIGABRT,
        ),
        (
            "abort",
            0xC000_0409,
            "SIGABRT/SI_TKILL",
            ExitReason::SIGABRT,
        ),
        (
            "panic that cannot unwind",
            0xC000_0409,
            "SIGABRT/SI_TKILL",
            ExitReason::SIGABRT,
        ),
    ] {
        let (ended, _, last) = run(&this_test, kind);
        let fatal = &last.fatal;
        assert_eq!(ended, code, "{kind}");
        assert_eq!(fatal.signal_code, signal, "{kind}");
        assert_eq!(last.agent.exit_reason, reason, "{kind}");
        assert!(
            fatal.message.contains(&format!("0x{code:08X}")),
            "{kind}: {}",
            fatal.message
        );
        if !kind.starts_with("two ") {
            assert_eq!(fatal.thread, "WORKER", "{kind}");
        }
        let trace = &fatal.stack_trace;
        let frames = trace.lines().filter(|line| line.starts_with('#')).count();
        assert!(frames >= 4, "{kind}: {trace}");
        assert!(trace.contains("\nbuild-id netdata "), "{kind}: {trace}");
        // only with the PDB beside the program
        if trace.contains("(src/crates/") {
            let function = match kind {
                "bad instruction" | "abort" => "crash",
                // not always in the function itself
                "two aborts" | "bad call" => "",
                "full stack" => "recurse",
                "protected address" => "write_constant",
                "panic that cannot unwind" => "cannot_unwind",
                _ => "read_invalid",
            };
            let function = format!("{}::{function}", module_path!());
            let found = kind == "bad call" || fatal.function.starts_with(&function);
            assert!(found, "{kind}: {trace}");
        }
        if kind == "bad address" {
            assert_eq!(fatal.fault_address, "0x8");
        }
    }
}

#[test]
fn a_panic_is_recorded_before_the_abort() {
    if let Some(kind) = nd_test::part() {
        return run_until_the_crash(kind);
    }
    let (code, exit, last) = run(&nd_test::this_test!(), "panic");
    assert_eq!(code, 0xC000_0409);
    assert_eq!(exit.exit.cause, "killed fatal");
    assert_eq!(last.agent.exit_reason, ExitReason::FATAL);
    assert!(last.fatal.message.contains("a part is broken"));
    assert!(last.fatal.stack_trace.contains("\nbuild-id netdata "));
}

#[test]
fn an_abort_of_rust_leaves_only_that_it_was_running() {
    if let Some(kind) = nd_test::part() {
        return run_until_the_crash(kind);
    }
    let (code, exit, last) = run(&nd_test::this_test!(), "abort of Rust");
    assert_eq!(code, 0xC000_0409);
    assert_eq!(exit.exit.cause, "killed hard");
    assert_eq!(last.agent.exit_reason, ExitReason::NONE);
}
