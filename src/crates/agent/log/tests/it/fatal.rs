// SPDX-License-Identifier: GPL-3.0-or-later
//! Fatal errors and panics, which end a process, and the redirection of its stderr.

use std::fmt::{self, Display, Formatter};
use std::path::Path;
use std::process::Command;

use nd_log::Logger;
use nd_test::this_test;

use crate::support::{ERROR, in_a_process, logger, settings};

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

/// The logger of this process, with this level for its files in `dir`.
fn installed(dir: &Path, level: &str) -> Logger {
    let logger = logger();
    logger.install().unwrap();
    let mut s = settings(dir, "");
    s.level = level.to_owned();
    logger.configure(&s);
    logger
}

/// Runs `call` on a thread of its own, as a fatal error of one thread of the daemon. A process that survives it
/// leaves with code 0.
fn on_a_thread(call: fn()) {
    let _ = std::thread::spawn(call).join();
}

fn boom() -> u32 {
    panic!("kaboom")
}

#[test]
fn a_fatal_error_is_logged_told_and_ends_the_process() {
    let ended = in_a_process(this_test!(), |dir| {
        let logger = installed(dir, "emergency");
        let report = dir.join("report");
        logger.set_fatal_hook(move |f| {
            let text = format!("{}|{:?}|{}", f.message, f.errno, f.function);
            std::fs::write(&report, text).unwrap();
        });
        let span = tracing::info_span!("work", source = "health", node = "n1");
        let _guard = span.enter();
        nd_log::fatal!(errno = 1, "boom {}", 7);
    });
    assert_eq!(ended.status.code(), Some(1));
    // the daemon log, although the level and the context say otherwise; the line of the C daemon
    assert_eq!(
        ended.lines("daemon.log"),
        [format!(
            r#"comm=netdata source=daemon level=alert {}="{}" msg_id=23e93dfccbf64e11aac858b9410d8a82 node=n1 msg="boom 7""#,
            ERROR.0, ERROR.1
        )]
    );
    assert_eq!(
        ended.text("report"),
        format!("boom 7|Some(\"{}\")|{}", ERROR.1, module_path!())
    );
}

#[test]
fn the_hook_runs_when_the_daemon_log_is_off() {
    let ended = in_a_process(this_test!(), |dir| {
        let logger = installed(dir, "emergency");
        let mut s = settings(dir, "");
        s.daemon = "off".to_owned();
        logger.configure(&s);
        logger.set_fatal_hook(|f| println!("hook {}", f.message));
        nd_log::fatal!("silent {}", 1);
    });
    assert_eq!(ended.status.code(), Some(1));
    assert!(ended.stdout.contains("hook silent 1"), "{}", ended.stdout);
}

#[test]
fn a_fatal_inside_a_fatal_exits_at_once() {
    let ended = in_a_process(this_test!(), |dir| {
        installed(dir, "emergency").set_fatal_hook(|_| nd_log::fatal!("again"));
        nd_log::fatal!("first");
    });
    assert_eq!(ended.status.code(), Some(1));
    let stderr = ended.stderr;
    let latest = format!(
        "RECURSIVE FATAL STATEMENTS, latest from {}() of ",
        module_path!()
    );
    assert!(stderr.contains(&latest), "{stderr}");
    assert!(
        stderr.contains("EXITING NOW! 23e93dfccbf64e11aac858b9410d8a82"),
        "{stderr}"
    );
}

#[test]
fn a_panicking_argument_does_not_keep_a_fatal_from_ending_the_process() {
    let ended = in_a_process(this_test!(), |dir| {
        let report = dir.join("report");
        installed(dir, "emergency")
            .set_fatal_hook(move |f| std::fs::write(&report, &f.message).unwrap());
        on_a_thread(|| nd_log::fatal!("cause {} {}", 7, Panics));
    });
    assert_eq!(ended.status.code(), Some(1));
    let log = ended.lines("daemon.log");
    assert_eq!(log.len(), 1, "{log:?}");
    assert!(
        log[0].ends_with(r#"msg="cause 7  (formatting panicked)""#),
        "{log:?}"
    );
    assert_eq!(ended.text("report"), "cause 7  (formatting panicked)");
}

#[test]
fn a_panic_before_the_fatal_event_ends_the_process() {
    let ended = in_a_process(this_test!(), |dir| {
        installed(dir, "emergency");
        on_a_thread(|| nd_log::fatal!("cause {}", boom()));
    });
    assert_eq!(ended.status.code(), Some(1));
    let stderr = ended.stderr;
    assert!(stderr.contains("and it could not be logged"), "{stderr}");
}

#[test]
fn a_panic_of_the_hook_ends_the_process() {
    let ended = in_a_process(this_test!(), |dir| {
        installed(dir, "emergency").set_fatal_hook(|_| panic!("kaboom"));
        on_a_thread(|| nd_log::fatal!("cause"));
    });
    assert_eq!(ended.status.code(), Some(1));
    let log = ended.lines("daemon.log");
    assert!(log.iter().any(|l| l.ends_with("msg=cause")), "{log:?}");
}

#[test]
fn a_fatal_without_a_logger_reaches_stderr() {
    let ended = in_a_process(this_test!(), |_| {
        nd_log::fatal!(errno = 2, "nobody listens, {}", 5);
    });
    assert_eq!(ended.status.code(), Some(1));
    let stderr = ended.stderr;
    assert!(stderr.contains(r#"msg="nobody listens, 5""#), "{stderr}");
    assert!(stderr.contains(&format!("{}=\"2, ", ERROR.0)), "{stderr}");
}

#[test]
fn a_fatal_while_formatting_reaches_stderr() {
    let ended = in_a_process(this_test!(), |dir| {
        installed(dir, "info");
        tracing::error!("{}", While(|| nd_log::fatal!(errno = 1, "inner {}", 3)));
    });
    assert_eq!(ended.status.code(), Some(1));
    let stderr = ended.stderr;
    assert!(stderr.contains(r#"msg="inner 3""#), "{stderr}");
    assert!(stderr.contains("level=alert"), "{stderr}");
    assert!(!stderr.contains("could not be logged"), "{stderr}");
}

#[test]
fn a_panic_while_formatting_is_reported() {
    let ended = in_a_process(this_test!(), |dir| {
        installed(dir, "info");
        std::panic::set_hook(Box::new(|info| tracing::error!("panicked: {info}")));
        let _ = std::panic::catch_unwind(|| tracing::error!("lost {}", Panics));
    });
    let stderr = ended.stderr;
    assert!(
        stderr.contains("level=error")
            && stderr.contains(r#"msg="panicked: "#)
            && stderr.contains("kaboom"),
        "{stderr}"
    );
}

/// Nested events reach a global subscriber only; a scoped one is shielded by `tracing` itself.
#[test]
fn nothing_is_logged_while_a_line_is_formatted() {
    let ended = in_a_process(this_test!(), |dir| {
        installed(dir, "info");
        tracing::info!(
            "{}",
            While(|| {
                tracing::info!("nested one");
                tracing::info!("nested two");
            })
        );
    });
    assert!(ended.status.success());
    assert_eq!(
        ended.lines("daemon.log"),
        [r#"comm=netdata source=daemon level=info msg=done"#]
    );
}

#[test]
fn stderr_follows_the_collector_log() {
    let ended = in_a_process(this_test!(), |dir| {
        let logger = logger();
        logger.install().unwrap();
        let mut s = settings(dir, "");
        s.level = "emergency".to_owned();
        s.redirect_stderr = true;
        logger.configure(&s);
        eprintln!("one");
        std::fs::rename(dir.join("collector.log"), dir.join("collector.log.1")).unwrap();
        logger.reopen();
        eprintln!("two");
        let (shell, option) = if cfg!(windows) {
            ("cmd", "/c")
        } else {
            ("sh", "-c")
        };
        let status = Command::new(shell)
            .args([option, "echo three>&2"])
            .stderr(logger.child_stderr().unwrap())
            .status()
            .unwrap();
        assert!(status.success());
    });
    assert!(ended.status.success(), "{}", ended.stdout);
    assert_eq!(ended.text("collector.log.1"), "one\n");
    let new = ended.text("collector.log").replace("\r\n", "\n");
    assert_eq!(new, "two\nthree\n");
}
