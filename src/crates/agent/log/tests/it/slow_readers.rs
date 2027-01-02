// SPDX-License-Identifier: GPL-3.0-or-later
//! Pipes and terminals that nobody reads, or too slowly: they do not hold the daemon.

use std::io::Read as _;
use std::time::{Duration, Instant};

use crate::support::{fifo, logger, settings};

#[test]
fn a_reader_that_stops_reading_does_not_hold_the_daemon() {
    let dir = tempfile::tempdir().unwrap();
    let mut reader = fifo(&dir.path().join("daemon.log"));
    let logger = logger();
    let mut s = settings(dir.path(), "");
    s.flood_logs = 0;
    logger.configure(&s);
    let line = "y".repeat(10_000);
    tracing::subscriber::with_default(logger.subscriber(), || {
        let start = Instant::now();
        for _ in 0..100 {
            tracing::info!("{line}");
        }
        // one wait of a second: with one for every line it would be more than 90
        let took = start.elapsed();
        assert!(took < Duration::from_secs(30), "{took:?}");

        // once it reads again, whole lines come through
        let mut buf = vec![0; 1 << 20];
        while reader.read(&mut buf).is_ok_and(|n| n > 0) {}
        tracing::info!("back");
        let n = reader.read(&mut buf).unwrap();
        let text = String::from_utf8_lossy(&buf[..n]);
        assert!(
            text.starts_with('\n') && text.ends_with("msg=back\n"),
            "{text}"
        );
    });
}

/// Runs `work` on a thread of its own, and fails instead of hanging with it.
fn within(limit: Duration, work: impl FnOnce() + Send + 'static) -> bool {
    let (done, finished) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        work();
        let _ = done.send(());
    });
    finished.recv_timeout(limit).is_ok()
}

#[test]
fn a_terminal_that_nobody_reads_does_not_hold_the_daemon() {
    let dir = tempfile::tempdir().unwrap();
    let pty = nix::pty::openpty(None, None).unwrap();
    let terminal = nix::unistd::ttyname(&pty.slave).unwrap();
    let logger = logger();
    let mut s = settings(dir.path(), "");
    s.flood_logs = 0;
    s.daemon = terminal.display().to_string();
    s.collector = s.daemon.clone();
    logger.configure(&s);

    let child_stderr = logger.child_stderr().unwrap();
    let finished = within(nd_test::LIMIT, move || {
        tracing::subscriber::with_default(logger.subscriber(), || {
            let line = "y".repeat(10_000);
            for _ in 0..100 {
                tracing::info!("{line}");
            }
        });
    });
    assert!(finished);
    // what other processes share is left as it was
    let flags = nix::fcntl::fcntl(&child_stderr, nix::fcntl::FcntlArg::F_GETFL).unwrap();
    assert_eq!(flags & libc::O_NONBLOCK, 0);
    // a hung write of a failed run ends with the master
    drop(pty.master);
}

#[test]
fn a_slow_reader_does_not_add_up_the_waits() {
    const CALLS: u32 = 30;
    let dir = tempfile::tempdir().unwrap();
    let mut reader = fifo(&dir.path().join("daemon.log"));
    let logger = logger();
    let mut s = settings(dir.path(), "");
    s.flood_logs = 0;
    logger.configure(&s);
    let line = "y".repeat(8_000);
    // fills the pipe: 8 lines are just under its 64 KiB
    tracing::subscriber::with_default(logger.subscriber(), || {
        for _ in 0..8 {
            tracing::info!("{line}");
        }
    });

    let stop = std::sync::atomic::AtomicBool::new(false);
    let longest = std::thread::scope(|scope| {
        scope.spawn(|| {
            let mut buf = [0; 4096];
            while !stop.load(std::sync::atomic::Ordering::Relaxed) {
                std::thread::sleep(Duration::from_millis(300));
                let _ = reader.read(&mut buf);
            }
        });
        let calls: Vec<_> = (0..CALLS)
            .map(|_| {
                scope.spawn(|| {
                    tracing::subscriber::with_default(logger.subscriber(), || {
                        let start = Instant::now();
                        tracing::info!("{line}");
                        start.elapsed()
                    })
                })
            })
            .collect();
        let longest = calls.into_iter().map(|c| c.join().unwrap()).max().unwrap();
        stop.store(true, std::sync::atomic::Ordering::Relaxed);
        longest
    });
    // a second for each, side by side. One after the other, each line needs two reads
    let added_up = Duration::from_millis(600) * CALLS;
    assert!(longest < added_up / 2, "{longest:?}");
}

// FreeBSD has no program `setsid`
#[cfg(target_os = "linux")]
#[test]
fn a_terminal_that_cannot_be_opened_by_name() {
    if nd_test::part().is_some() {
        let logger = logger();
        tracing::subscriber::with_default(logger.subscriber(), || tracing::info!("still here"));
        return;
    }
    let pty = nix::pty::openpty(None, None).unwrap();
    // as for a daemon that gave up the user that owns the terminal; root opens it anyway
    nix::sys::stat::fchmod(&pty.slave, nix::sys::stat::Mode::empty()).unwrap();
    let again = nd_test::this_test!().as_part("terminal");
    let variables = again
        .get_envs()
        .filter_map(|(name, value)| Some((name, value?)));
    // setsid makes it the controlling terminal of the child
    let status = std::process::Command::new("setsid")
        .arg("--ctty")
        .arg(again.get_program())
        .args(again.get_args())
        .envs(variables)
        .stdin(pty.slave.try_clone().unwrap())
        .stdout(std::process::Stdio::null())
        .stderr(pty.slave.try_clone().unwrap())
        .status()
        .unwrap();
    assert!(status.success(), "{status:?}");
    let mut buf = [0; 4096];
    let n = nix::unistd::read(&pty.master, &mut buf).unwrap();
    let text = String::from_utf8_lossy(&buf[..n]);
    assert!(text.contains("msg=\"still here\""), "{text}");
}
