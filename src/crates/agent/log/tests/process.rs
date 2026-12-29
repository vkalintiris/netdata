// SPDX-License-Identifier: GPL-3.0-or-later
//! What concerns the whole process, run in a child: fatal errors and the redirection of stderr.

mod common;

use std::process::{Command, Output};

use common::{lines, logger, settings};

const CASE: &str = "ND_LOG_TEST_CASE";
const DIR: &str = "ND_LOG_TEST_DIR";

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
            let status = Command::new("sh")
                .args(["-c", "echo three >&2"])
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
        [
            r#"comm=netdata source=daemon level=alert errno="1, Operation not permitted" msg_id=23e93dfccbf64e11aac858b9410d8a82 node=n1 msg="boom 7""#
        ]
    );
    assert_eq!(
        std::fs::read_to_string(dir.path().join("report")).unwrap(),
        "boom 7|Some(\"1, Operation not permitted\")|process"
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

#[test]
fn stderr_follows_the_collector_log() {
    let dir = tempfile::tempdir().unwrap();
    let out = run("redirect", dir.path());
    assert!(out.status.success(), "{out:?}");
    let read = |name: &str| std::fs::read_to_string(dir.path().join(name)).unwrap();
    assert_eq!(read("collector.log.1"), "one\n");
    assert_eq!(read("collector.log"), "two\nthree\n");
}
