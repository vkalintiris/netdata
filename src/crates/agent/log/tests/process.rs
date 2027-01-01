// SPDX-License-Identifier: GPL-3.0-or-later
//! What concerns the whole process, run in a child: fatal errors, panics and the redirection of stderr.

mod common;

use std::fmt::{self, Display, Formatter};
use std::process::{Command, Output};

use common::{ERROR, lines, logger, settings};

const CASE: &str = "ND_LOG_TEST_CASE";
const DIR: &str = "ND_LOG_TEST_DIR";

/// An argument that panics while it is formatted.
struct Panics;

impl Display for Panics {
    fn fmt(&self, _: &mut Formatter<'_>) -> fmt::Result {
        panic!("kaboom")
    }
}

/// An argument whose formatting makes the call, and then writes a word.
struct While(fn());

impl Display for While {
    fn fmt(&self, f: &mut Formatter<'_>) -> fmt::Result {
        (self.0)();
        f.write_str("done")
    }
}

/// Runs `call` on a thread of its own, as a fatal error of one thread of the daemon. A process that survives it
/// leaves with code 0.
fn on_a_thread(call: fn()) -> ! {
    let _ = std::thread::spawn(call).join();
    std::process::exit(0)
}

fn boom() -> u32 {
    panic!("kaboom")
}

/// Runs `case` in a new process of this test binary.
fn run(case: &str, dir: &std::path::Path) -> Output {
    Command::new(std::env::current_exe().unwrap())
        .args(["child", "--exact", "--nocapture"])
        .env(CASE, case)
        .env(DIR, dir)
        .output()
        .unwrap()
}

#[test]
fn child() {
    let (Ok(case), Ok(dir)) = (std::env::var(CASE), std::env::var(DIR)) else {
        return;
    };
    let dir = std::path::PathBuf::from(dir);
    let logger = logger();
    if case == "no-logger" {
        nd_log::fatal!(errno = 2, "nobody listens, {}", 5);
    }
    logger.install().unwrap();
    let mut s = settings(&dir, "");
    s.level = "emergency".to_owned();
    s.redirect_stderr = case == "redirect";
    match case.as_str() {
        "redirect" => {
            logger.configure(&s);
            eprintln!("one");
            std::fs::rename(dir.join("collector.log"), dir.join("collector.log.1")).unwrap();
            logger.reopen();
            eprintln!("two");
            let fd = logger.child_stderr().unwrap();
            let (shell, option) = if cfg!(windows) {
                ("cmd", "/c")
            } else {
                ("sh", "-c")
            };
            let status = Command::new(shell)
                .args([option, "echo three>&2"])
                .stderr(fd)
                .status()
                .unwrap();
            assert!(status.success());
        }
        "no-logger-output" => {
            s.daemon = "off".to_owned();
            logger.configure(&s);
            logger.set_fatal_hook(|f| println!("hook {}", f.message));
            nd_log::fatal!("silent {}", 1);
        }
        "recursive" => {
            logger.configure(&s);
            logger.set_fatal_hook(|_| nd_log::fatal!("again"));
            nd_log::fatal!("first");
        }
        "panicking-argument" => {
            logger.configure(&s);
            let report = dir.join("report");
            logger.set_fatal_hook(move |f| std::fs::write(&report, &f.message).unwrap());
            on_a_thread(|| nd_log::fatal!("cause {} {}", 7, Panics));
        }
        "panicking-expression" => {
            logger.configure(&s);
            on_a_thread(|| nd_log::fatal!("cause {}", boom()));
        }
        "panicking-hook" => {
            logger.configure(&s);
            logger.set_fatal_hook(|_| panic!("kaboom"));
            on_a_thread(|| nd_log::fatal!("cause"));
        }
        "fatal-while-formatting" => {
            s.level = "info".to_owned();
            logger.configure(&s);
            tracing::error!("{}", While(|| nd_log::fatal!(errno = 1, "inner {}", 3)));
        }
        // nested events reach a global subscriber only; a scoped one is shielded by `tracing` itself
        "nested" => {
            s.level = "info".to_owned();
            logger.configure(&s);
            tracing::info!(
                "{}",
                While(|| {
                    tracing::info!("nested one");
                    tracing::info!("nested two");
                })
            );
        }
        "panic-report" => {
            s.level = "info".to_owned();
            logger.configure(&s);
            std::panic::set_hook(Box::new(|info| tracing::error!("panicked: {info}")));
            let _ = std::panic::catch_unwind(|| tracing::error!("lost {}", Panics));
        }
        _ => {
            logger.configure(&s);
            let report = dir.join("report");
            logger.set_fatal_hook(move |f| {
                let text = format!("{}|{:?}|{}", f.message, f.errno, f.function);
                std::fs::write(&report, text).unwrap();
            });
            let span = tracing::info_span!("work", source = "health", node = "n1");
            let _guard = span.enter();
            nd_log::fatal!(errno = 1, "boom {}", 7);
        }
    }
}

#[test]
fn a_fatal_error_is_logged_told_and_ends_the_process() {
    let dir = tempfile::tempdir().unwrap();
    assert_eq!(run("fatal", dir.path()).status.code(), Some(1));
    // the daemon log, although the level and the context say otherwise; the line of the C daemon
    assert_eq!(
        lines(dir.path().join("daemon.log")),
        [format!(
            r#"comm=netdata source=daemon level=alert {}="{}" msg_id=23e93dfccbf64e11aac858b9410d8a82 node=n1 msg="boom 7""#,
            ERROR.0, ERROR.1
        )]
    );
    assert_eq!(
        std::fs::read_to_string(dir.path().join("report")).unwrap(),
        format!("boom 7|Some(\"{}\")|process", ERROR.1)
    );
}

#[test]
fn the_hook_runs_when_the_daemon_log_is_off() {
    let dir = tempfile::tempdir().unwrap();
    let out = run("no-logger-output", dir.path());
    assert_eq!(out.status.code(), Some(1));
    assert!(String::from_utf8_lossy(&out.stdout).contains("hook silent 1"));
}

#[test]
fn a_fatal_inside_a_fatal_exits_at_once() {
    let dir = tempfile::tempdir().unwrap();
    let out = run("recursive", dir.path());
    assert_eq!(out.status.code(), Some(1));
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(
        stderr.contains("RECURSIVE FATAL STATEMENTS, latest from process() of "),
        "{stderr}"
    );
    assert!(
        stderr.contains("EXITING NOW! 23e93dfccbf64e11aac858b9410d8a82"),
        "{stderr}"
    );
}

/// The stderr of a case that must end with code 1.
fn died(case: &str, dir: &std::path::Path) -> String {
    let out = run(case, dir);
    assert_eq!(out.status.code(), Some(1), "{out:?}");
    String::from_utf8_lossy(&out.stderr).into_owned()
}

#[test]
fn a_panicking_argument_does_not_keep_a_fatal_from_ending_the_process() {
    let dir = tempfile::tempdir().unwrap();
    died("panicking-argument", dir.path());
    let log = lines(dir.path().join("daemon.log"));
    assert_eq!(log.len(), 1, "{log:?}");
    assert!(
        log[0].ends_with(r#"msg="cause 7  (formatting panicked)""#),
        "{log:?}"
    );
    assert_eq!(
        std::fs::read_to_string(dir.path().join("report")).unwrap(),
        "cause 7  (formatting panicked)"
    );
}

#[test]
fn a_panic_around_the_event_ends_the_process() {
    let dir = tempfile::tempdir().unwrap();
    let stderr = died("panicking-expression", dir.path());
    assert!(stderr.contains("and it could not be logged"), "{stderr}");

    died("panicking-hook", dir.path());
    let log = lines(dir.path().join("daemon.log"));
    assert!(log.iter().any(|l| l.ends_with("msg=cause")), "{log:?}");
}

#[test]
fn a_fatal_without_a_logger_reaches_stderr() {
    let dir = tempfile::tempdir().unwrap();
    let stderr = died("no-logger", dir.path());
    assert!(stderr.contains(r#"msg="nobody listens, 5""#), "{stderr}");
    assert!(stderr.contains(&format!("{}=\"2, ", ERROR.0)), "{stderr}");
}

#[test]
fn a_fatal_while_formatting_reaches_stderr() {
    let dir = tempfile::tempdir().unwrap();
    let stderr = died("fatal-while-formatting", dir.path());
    assert!(stderr.contains(r#"msg="inner 3""#), "{stderr}");
    assert!(stderr.contains("level=alert"), "{stderr}");
    assert!(!stderr.contains("could not be logged"), "{stderr}");
}

#[test]
fn a_panic_while_formatting_is_reported() {
    let dir = tempfile::tempdir().unwrap();
    let out = run("panic-report", dir.path());
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(
        stderr.contains("level=error")
            && stderr.contains(r#"msg="panicked: "#)
            && stderr.contains("kaboom"),
        "{stderr}"
    );
}

#[test]
fn nothing_is_logged_while_a_line_is_formatted() {
    let dir = tempfile::tempdir().unwrap();
    assert!(run("nested", dir.path()).status.success());
    assert_eq!(
        lines(dir.path().join("daemon.log")),
        [r#"comm=netdata source=daemon level=info msg=done"#]
    );
}

#[test]
fn stderr_follows_the_collector_log() {
    let dir = tempfile::tempdir().unwrap();
    let out = run("redirect", dir.path());
    assert!(out.status.success(), "{out:?}");
    let read = |name: &str| std::fs::read_to_string(dir.path().join(name)).unwrap();
    assert_eq!(read("collector.log.1"), "one\n");
    let new = read("collector.log").replace("\r\n", "\n");
    assert_eq!(new, "two\nthree\n");
}
