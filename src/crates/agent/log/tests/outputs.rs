// SPDX-License-Identifier: GPL-3.0-or-later
//! The journal and syslog sockets, the environment of plugins, and outputs that do not work.

#![cfg(unix)]

mod common;

use std::collections::BTreeMap;
use std::io::{IoSliceMut, Read as _, Seek as _};
use std::os::fd::{AsRawFd as _, FromRawFd as _, OwnedFd};
use std::os::unix::net::UnixDatagram;
use std::path::Path;
use std::time::{Duration, Instant};

use common::{INVOCATION, logger, settings};
use nix::sys::socket::{ControlMessageOwned, MsgFlags, recvmsg};

/// A datagram, or the content of the memory file that came instead.
fn receive(socket: &UnixDatagram) -> (bool, Vec<u8>) {
    let mut buf = vec![0; 65536];
    let mut space = nix::cmsg_space!([i32; 1]);
    let (len, fd) = {
        let mut iov = [IoSliceMut::new(&mut buf)];
        let msg = recvmsg::<()>(
            socket.as_raw_fd(),
            &mut iov,
            Some(&mut space),
            MsgFlags::empty(),
        )
        .unwrap();
        let fd = msg.cmsgs().unwrap().find_map(|c| match c {
            ControlMessageOwned::ScmRights(fds) => fds.first().copied(),
            _ => None,
        });
        (msg.bytes, fd)
    };
    let Some(fd) = fd else {
        buf.truncate(len);
        return (false, buf);
    };
    // SAFETY: the kernel has just given this descriptor to the process, and nothing else owns it
    let mut file = std::fs::File::from(unsafe { OwnedFd::from_raw_fd(fd) });
    file.rewind().unwrap();
    let mut data = Vec::new();
    file.read_to_end(&mut data).unwrap();
    (true, data)
}

/// The fields of a datagram of the native protocol, without those that change from run to run.
fn fields(mut data: &[u8]) -> BTreeMap<String, String> {
    let mut fields = BTreeMap::new();
    while let Some(end) = data.iter().position(|&c| c == b'=' || c == b'\n') {
        let key = String::from_utf8(data[..end].to_vec()).unwrap();
        let (value, rest) = if data[end] == b'=' {
            let rest = &data[end + 1..];
            let n = rest.iter().position(|&c| c == b'\n').unwrap();
            (&rest[..n], &rest[n + 1..])
        } else {
            let rest = &data[end + 1..];
            let n = u64::from_le_bytes(rest[..8].try_into().unwrap()) as usize;
            (&rest[8..8 + n], &rest[8 + n + 1..])
        };
        fields.insert(key, String::from_utf8(value.to_vec()).unwrap());
        data = rest;
    }
    for key in ["TID", "THREAD_TAG", "CODE_LINE", "CODE_FILE", "CODE_FUNC"] {
        assert!(fields.remove(key).is_some(), "no {key} in {fields:?}");
    }
    fields
}

fn map(pairs: &[(&str, &str)]) -> BTreeMap<String, String> {
    pairs
        .iter()
        .map(|(k, v)| ((*k).to_owned(), (*v).to_owned()))
        .collect()
}

fn socket(path: &Path) -> UnixDatagram {
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    let socket = UnixDatagram::bind(path).unwrap();
    socket
        .set_read_timeout(Some(Duration::from_secs(5)))
        .unwrap();
    socket
}

// the datagrams of the C program for the same calls
#[test]
fn the_journal_of_the_namespace() {
    let dir = tempfile::tempdir().unwrap();
    // under the host prefix the namespace is searched first
    let namespace = socket(&dir.path().join("run/systemd/journal.netdata/socket"));
    let _default = socket(&dir.path().join("run/systemd/journal/socket"));
    let logger = logger();
    let mut s = settings(dir.path(), "");
    s.daemon = "journal".to_owned();
    s.collector = "journal".to_owned();
    s.host_prefix = dir.path().display().to_string();
    logger.configure(&s);

    let large = "x".repeat(400_000);
    let sender = std::thread::Builder::new()
        .name("sender".to_owned())
        .spawn({
            let logger = logger.clone();
            let large = large.clone();
            move || {
                tracing::subscriber::with_default(logger.subscriber(), || {
                    tracing::error!(errno = 2, "cannot open '/tmp/x'");
                    tracing::info!(node = "node one", "two\nlines");
                    tracing::info!("{large}");
                });
            }
        })
        .unwrap();

    let common = [
        ("SYSLOG_IDENTIFIER", "netdata"),
        ("ND_LOG_SOURCE", "daemon"),
        ("INVOCATION_ID", INVOCATION),
    ];
    let expect = |extra: &[(&str, &str)]| {
        let mut all = map(&common);
        all.extend(map(extra));
        all
    };
    let (in_file, data) = receive(&namespace);
    assert!(!in_file);
    assert_eq!(
        fields(&data),
        expect(&[
            ("PRIORITY", "3"),
            ("ERRNO", "2"),
            ("MESSAGE", "cannot open '/tmp/x'")
        ])
    );
    assert_eq!(
        fields(&receive(&namespace).1),
        expect(&[
            ("PRIORITY", "6"),
            ("ND_NIDL_NODE", "node one"),
            ("MESSAGE", "two\nlines")
        ])
    );
    // macOS has no such files, and no journal either
    if cfg!(not(target_os = "macos")) {
        let (in_file, data) = receive(&namespace);
        assert!(in_file);
        assert_eq!(fields(&data)["MESSAGE"], large);
    }
    sender.join().unwrap();

    let env: BTreeMap<_, _> = logger.child_env().into_iter().collect();
    assert_eq!(env["NETDATA_LOG_METHOD"], "journal");
    assert_eq!(
        env["NETDATA_SYSTEMD_JOURNAL_PATH"],
        format!(
            "{}/run/systemd/journal.netdata/socket",
            dir.path().display()
        )
    );
}

#[test]
fn syslog_gets_the_logfmt_line() {
    let dir = tempfile::tempdir().unwrap();
    let syslog = socket(&dir.path().join("log"));
    let logger = logger();
    let mut s = settings(dir.path(), "");
    s.daemon = "json@syslog".to_owned();
    s.facility = "local3".to_owned();
    s.syslog_socket = dir.path().join("log");
    logger.configure(&s);
    tracing::subscriber::with_default(logger.subscriber(), || tracing::warn!("careful"));

    let text = String::from_utf8(receive(&syslog).1).unwrap();
    // local3 is 19, warning is 4
    assert!(text.starts_with("<156>"), "{text}");
    let after_date = &text["<156>Mmm dd hh:mm:ss ".len()..];
    let tag = format!("netdata[{}]: time=", std::process::id());
    assert!(after_date.starts_with(&tag), "{text}");
    assert!(text.ends_with(" msg=careful"), "{text}");

    // the kernel of FreeBSD may refuse it
    if cfg!(not(target_os = "freebsd")) {
        let long = "x".repeat(3000);
        tracing::subscriber::with_default(logger.subscriber(), || tracing::warn!("{long}"));
        let text = String::from_utf8(receive(&syslog).1).unwrap();
        assert!(text.ends_with(&long), "{text}");
    }
}

// the values a C program printed after the same settings, with facility "security" and level "warn"
#[test]
fn the_environment_of_plugins() {
    let dir = tempfile::tempdir().unwrap();
    let logger = logger();
    let file = format!("level=error@{}/c.log", dir.path().display());
    // elsewhere it is another name of `auth`, FreeBSD has it as a facility of its own
    let facility = if cfg!(target_os = "freebsd") {
        "security"
    } else {
        "auth"
    };
    for (setting, method, format, level) in [
        ("syslog", "syslog", "logfmt", "warning"),
        ("stderr", "stderr", "logfmt", "warning"),
        ("system", "stderr", "logfmt", "warning"),
        ("stdout", "stderr", "logfmt", "warning"),
        ("json@/dev/null", "stderr", "logfmt", "warning"),
        ("off", "stderr", "logfmt", "warning"),
        ("json,level=debug@stderr", "stderr", "json", "debug"),
        (file.as_str(), "stderr", "logfmt", "error"),
    ] {
        let mut s = settings(dir.path(), "");
        s.facility = "security".to_owned();
        s.level = "warn".to_owned();
        s.flood_logs = 7;
        s.flood_period = 90;
        s.collector = setting.to_owned();
        logger.configure(&s);
        let expected = [
            ("NETDATA_INVOCATION_ID", INVOCATION),
            ("NETDATA_LOG_METHOD", method),
            ("NETDATA_LOG_FORMAT", format),
            ("NETDATA_LOG_LEVEL", level),
            ("NETDATA_SYSLOG_FACILITY", facility),
            ("NETDATA_ERRORS_THROTTLE_PERIOD", "90"),
            ("NETDATA_ERRORS_PER_PERIOD", "7"),
        ];
        let env: Vec<(&str, String)> = logger.child_env();
        let env: Vec<(&str, &str)> = env.iter().map(|(k, v)| (*k, v.as_str())).collect();
        assert_eq!(env, expected, "{setting}");
    }
}

#[test]
fn a_reader_that_stops_reading_does_not_hold_the_daemon() {
    let dir = tempfile::tempdir().unwrap();
    let fifo = dir.path().join("daemon.log");
    nix::unistd::mkfifo(&fifo, nix::sys::stat::Mode::S_IRWXU).unwrap();
    let mut reader = {
        use std::os::unix::fs::OpenOptionsExt as _;
        std::fs::OpenOptions::new()
            .read(true)
            .custom_flags(libc::O_NONBLOCK)
            .open(&fifo)
            .unwrap()
    };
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
        // one wait, not one for every line
        assert!(
            start.elapsed() < Duration::from_secs(3),
            "{:?}",
            start.elapsed()
        );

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

#[test]
fn errno_zero_is_not_sent_to_the_journal() {
    let dir = tempfile::tempdir().unwrap();
    let journal = socket(&dir.path().join("journal"));
    let logger = logger();
    let mut s = settings(dir.path(), "");
    s.daemon = "journal".to_owned();
    s.journal_socket = Some(dir.path().join("journal"));
    logger.configure(&s);
    tracing::subscriber::with_default(logger.subscriber(), || tracing::info!(errno = 0, "fine"));
    assert!(!fields(&receive(&journal).1).contains_key("ERRNO"));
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
    let finished = within(Duration::from_secs(4), move || {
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
    let dir = tempfile::tempdir().unwrap();
    let fifo = dir.path().join("daemon.log");
    nix::unistd::mkfifo(&fifo, nix::sys::stat::Mode::S_IRWXU).unwrap();
    let mut reader = {
        use std::os::unix::fs::OpenOptionsExt as _;
        std::fs::OpenOptions::new()
            .read(true)
            .custom_flags(libc::O_NONBLOCK)
            .open(&fifo)
            .unwrap()
    };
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
        let calls: Vec<_> = (0..8)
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
    assert!(longest < Duration::from_millis(1600), "{longest:?}");
}

// FreeBSD has no program `setsid`
#[cfg(target_os = "linux")]
#[test]
fn a_terminal_that_cannot_be_opened_by_name() {
    const CASE: &str = "ND_LOG_TEST_TERMINAL";
    if std::env::var_os(CASE).is_some() {
        let logger = logger();
        tracing::subscriber::with_default(logger.subscriber(), || tracing::info!("still here"));
        return;
    }
    let pty = nix::pty::openpty(None, None).unwrap();
    // as for a daemon that gave up the user that owns the terminal; root opens it anyway
    nix::sys::stat::fchmod(&pty.slave, nix::sys::stat::Mode::empty()).unwrap();
    // setsid makes it the controlling terminal of the child
    let status = std::process::Command::new("setsid")
        .arg("--ctty")
        .arg(std::env::current_exe().unwrap())
        .args(["a_terminal_that_cannot_be_opened_by_name", "--exact"])
        .env(CASE, "1")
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
