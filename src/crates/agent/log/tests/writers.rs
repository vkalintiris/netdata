// SPDX-License-Identifier: GPL-3.0-or-later
//! The lines that writers of their own write: no caller waits, and nothing is lost at the end of the process.

#![cfg(unix)]

mod common;

use std::fs::{OpenOptions, read_to_string, rename};
use std::io::Read as _;
use std::os::unix::fs::OpenOptionsExt as _;
use std::path::Path;
use std::process::Command;
use std::time::{Duration, Instant};

use common::{logger, settings};
use nd_log::Logger;
use nix::sys::resource::{Resource, setrlimit};
use nix::sys::signal::{SaFlags, SigAction, SigHandler, SigSet, Signal, sigaction};

const CASE: &str = "ND_LOG_TEST_WRITERS";
const DIR: &str = "ND_LOG_TEST_DIR";
const LINES: usize = 3000;

fn with_writers(dir: &Path) -> Logger {
    let logger = logger();
    let mut s = settings(dir, "");
    s.flood_logs = 0;
    logger.configure(&s);
    logger.start_writers().unwrap();
    logger
}

fn log_numbers() {
    for n in 0..LINES {
        tracing::info!("n{n}");
    }
}

/// The numbers of [`log_numbers`] in a log.
fn numbers(text: &str) -> Vec<usize> {
    text.lines()
        .filter_map(|l| l.split_once("msg=n")?.1.parse().ok())
        .collect()
}

/// The sum of what a log says is lost.
fn lost(text: &str) -> usize {
    text.lines()
        .filter_map(|l| {
            l.split_once("LOG QUEUE: ")?
                .1
                .split_once(' ')?
                .0
                .parse::<usize>()
                .ok()
        })
        .sum()
}

extern "C" fn on_deadly_signal(_: i32) {
    nd_log::flush();
}

/// Not a test by itself: the other process of [`run`].
#[test]
fn child() {
    let (Ok(case), Ok(dir)) = (std::env::var(CASE), std::env::var(DIR)) else {
        return;
    };
    let dir = std::path::PathBuf::from(dir);
    let logger = with_writers(&dir);
    logger.install().unwrap();
    match case.as_str() {
        "exit" => {
            log_numbers();
            std::process::exit(0)
        }
        "fatal" => {
            logger.set_fatal_hook(|_| {
                tracing::info!("from the hook");
                // SAFETY: _exit() has no preconditions
                unsafe { libc::_exit(1) }
            });
            log_numbers();
            nd_log::fatal!("the cause")
        }
        "crash" => {
            let action = SigAction::new(
                SigHandler::Handler(on_deadly_signal),
                SaFlags::SA_ONSTACK,
                SigSet::empty(),
            );
            // SAFETY: the handler only waits
            unsafe { sigaction(Signal::SIGABRT, &action) }.unwrap();
            log_numbers();
            std::process::abort()
        }
        "stuck" => {
            // nobody reads this pipe: the first line that finds no room waits for a second, the others not
            log_numbers();
            nd_log::fatal!("the cause")
        }
        "full" => {
            let ignore = SigAction::new(SigHandler::SigIgn, SaFlags::empty(), SigSet::empty());
            // SAFETY: no code runs for an ignored signal
            unsafe { sigaction(Signal::SIGXFSZ, &ignore) }.unwrap();
            let forever = libc::RLIM_INFINITY;
            setrlimit(Resource::RLIMIT_FSIZE, 1000, forever).unwrap();
            log_numbers();
            assert!(logger.flush());
            setrlimit(Resource::RLIMIT_FSIZE, forever, forever).unwrap();
            tracing::info!("room again");
            std::process::exit(0)
        }
        "full-fatal" => {
            let ignore = SigAction::new(SigHandler::SigIgn, SaFlags::empty(), SigSet::empty());
            // SAFETY: no code runs for an ignored signal
            unsafe { sigaction(Signal::SIGXFSZ, &ignore) }.unwrap();
            setrlimit(Resource::RLIMIT_FSIZE, 0, libc::RLIM_INFINITY).unwrap();
            tracing::error!("not why");
            nd_log::fatal!("the cause")
        }
        other => panic!("{other}"),
    }
}

fn run(case: &str, dir: &Path) -> std::process::ExitStatus {
    output(case, dir).status
}

fn output(case: &str, dir: &Path) -> std::process::Output {
    Command::new(std::env::current_exe().unwrap())
        .args(["child", "--exact", "--nocapture"])
        .env(CASE, case)
        .env(DIR, dir)
        .output()
        .unwrap()
}

#[test]
fn nothing_is_lost_at_the_end_of_the_process() {
    for case in ["exit", "fatal", "crash"] {
        let dir = tempfile::tempdir().unwrap();
        let status = run(case, dir.path());
        assert_eq!(status.success(), case == "exit", "{case}: {status:?}");
        let log = read_to_string(dir.path().join("daemon.log")).unwrap();
        assert!(numbers(&log).into_iter().eq(0..LINES), "{case}");
        if case == "fatal" {
            let mut last = log.lines().rev();
            assert!(last.next().unwrap().contains("from the hook"));
            assert!(last.next().unwrap().contains("the cause"));
        }
    }
}

#[test]
fn an_output_that_hangs_does_not_keep_a_process_that_ends() {
    let dir = tempfile::tempdir().unwrap();
    let _reader = fifo(&dir.path().join("daemon.log"));
    let start = Instant::now();
    assert_eq!(run("stuck", dir.path()).code(), Some(1));
    assert!(start.elapsed() < Duration::from_secs(8));
}

#[test]
fn a_full_disk_loses_whole_lines_and_the_log_says_how_many() {
    let dir = tempfile::tempdir().unwrap();
    assert!(run("full", dir.path()).success());
    let log = read_to_string(dir.path().join("daemon.log")).unwrap();
    // a line cut within its number still reads as one, and is counted as lost too
    let told = numbers(&log).len() + lost(&log);
    assert!(
        lost(&log) > 0 && (LINES..=LINES + 1).contains(&told),
        "{log}"
    );
    assert!(
        log.lines()
            .any(|l| l.starts_with("time=") && l.ends_with("msg=\"room again\"")),
        "{log}"
    );
}

#[test]
fn a_fatal_line_that_the_log_cannot_take_goes_to_stderr() {
    let dir = tempfile::tempdir().unwrap();
    let out = output("full-fatal", dir.path());
    assert_eq!(out.status.code(), Some(1));
    let said = String::from_utf8_lossy(&out.stderr);
    assert!(said.contains("the cause"), "{said}");
    assert!(!said.contains("not why"), "{said}");
}

/// A pipe as log file, with the end that reads from it.
fn fifo(path: &Path) -> std::fs::File {
    nix::unistd::mkfifo(path, nix::sys::stat::Mode::S_IRWXU).unwrap();
    OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NONBLOCK)
        .open(path)
        .unwrap()
}

#[test]
fn a_log_call_does_not_wait_and_what_is_lost_is_told() {
    let dir = tempfile::tempdir().unwrap();
    let mut reader = fifo(&dir.path().join("daemon.log"));
    let logger = with_writers(dir.path());
    tracing::subscriber::with_default(logger.subscriber(), || {
        let start = Instant::now();
        log_numbers();
        // the pipe holds a part of them, and the first that finds no room waits for a second
        assert!(start.elapsed() < Duration::from_millis(900));
        // another output is not held
        tracing::error!(source = "health", "elsewhere");
        assert!(logger.flush());

        let mut text = Vec::new();
        let mut buf = vec![0; 1 << 20];
        while let Ok(n @ 1..) = reader.read(&mut buf) {
            text.extend_from_slice(&buf[..n]);
        }
        tracing::info!("back");
        assert!(logger.flush());
        let n = reader.read(&mut buf).unwrap();
        text.extend_from_slice(&buf[..n]);
        let text = String::from_utf8(text).unwrap();
        let got = numbers(&text);
        assert!(got.is_sorted() && got.len() < LINES, "{}", got.len());
        assert!(text.contains("msg=back\n"));
        assert_eq!(got.len() + lost(&text), LINES);
    });
    assert!(
        read_to_string(dir.path().join("health.log"))
            .unwrap()
            .contains("elsewhere")
    );
}

#[test]
fn nothing_goes_to_a_rotated_file_after_reopen() {
    let dir = tempfile::tempdir().unwrap();
    let (new, old) = (
        dir.path().join("daemon.log"),
        dir.path().join("daemon.log.1"),
    );
    let logger = with_writers(dir.path());
    let subscriber = logger.subscriber();
    let logging = std::thread::spawn(move || {
        tracing::subscriber::with_default(subscriber, || {
            for _ in 0..10 {
                log_numbers();
            }
        });
    });
    std::thread::sleep(Duration::from_millis(20));
    rename(&new, &old).unwrap();
    logger.reopen();
    let size = old.metadata().unwrap().len();
    logging.join().unwrap();
    assert!(logger.flush());
    assert_eq!(old.metadata().unwrap().len(), size);

    let text = read_to_string(&old).unwrap() + &read_to_string(&new).unwrap();
    let all = numbers(&text);
    assert_eq!(all.len() + lost(&text), 10 * LINES);
    if lost(&text) == 0 {
        assert!(all.into_iter().eq((0..10).flat_map(|_| 0..LINES)));
    }
}

#[test]
fn a_finished_line_goes_to_the_collector_log_as_it_is() {
    let dir = tempfile::tempdir().unwrap();
    let logger = logger();
    logger.configure(&settings(dir.path(), ""));
    logger.collector_line(b"level=info msg=one\n".to_vec());
    logger.start_writers().unwrap();
    logger.collector_line(b"level=info msg=two\n".to_vec());
    assert!(logger.flush());
    assert_eq!(
        read_to_string(dir.path().join("collector.log")).unwrap(),
        "level=info msg=one\nlevel=info msg=two\n"
    );
}
