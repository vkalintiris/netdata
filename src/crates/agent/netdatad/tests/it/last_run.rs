// SPDX-License-Identifier: GPL-3.0-or-later
//! The status file: how a run ended, and what the next start says, repairs and reports with it.

use std::{
    fs,
    io::{Read, Write},
    net::TcpListener,
    os::unix::process::ExitStatusExt,
};

use nd_cli::Answer;
use nd_test::{LIMIT, wait_until};
use nix::sys::signal::Signal;

use crate::agent::Agent;

#[test]
fn a_stop_by_a_signal_is_an_exit_as_instructed() {
    let agent = Agent::new();
    agent.start().stop();
    assert_eq!(agent.status()["agent"]["status"], "exited");
    assert!(agent.reasons().contains("signal-terminate"));
    assert_eq!(agent.status()["host"]["architecture"], "test-machine");
    assert!(!agent.at("run/netdata.pid").exists());
    assert!(!agent.at("run/netdata.pipe").exists());
    let said = agent.next_start();
    assert!(said.contains("exit instructed"), "{said}");
}

#[test]
fn a_run_that_was_killed_is_told() {
    let agent = Agent::new();
    assert_eq!(agent.start().kill().signal(), Some(9));
    let said = agent.next_start();
    assert!(said.contains("killed hard"), "{said}");
}

#[test]
fn a_crash_is_told_at_once_and_at_the_next_start() {
    let agent = Agent::new();
    let running = agent.start();
    running.signal(Signal::SIGSEGV);
    assert_eq!(running.end().signal(), Some(11));
    // root does not open the log by its path where others can replace it, as in this directory. It tells it on stderr,
    // which goes to the log of the collectors
    let log = if nix::unistd::geteuid().is_root() {
        "log/collector.log"
    } else {
        "log/daemon.log"
    };
    let log = agent.text(log);
    assert!(log.contains("netdata dies of SIGSEGV"), "{log}");
    let reasons = agent.reasons();
    assert!(reasons.contains("signal-segmentation-fault"), "{reasons}");
    let said = agent.next_start();
    assert!(said.contains("deadly signal"), "{said}");
}

#[test]
fn a_fatal_error_is_told() {
    let agent = Agent::new();
    let running = agent.start();
    assert_eq!(agent.ask("fatal-agent").code, 255);
    assert_eq!(running.end().code(), Some(1));
    assert!(!agent.at("run/netdata.pipe").exists());
    let said = agent.next_start();
    assert!(said.contains("fatal and exit"), "{said}");
}

#[test]
fn a_stop_by_a_command_is_told() {
    let agent = Agent::new();
    let running = agent.start();
    assert_eq!(agent.ask("shutdown-agent"), Answer::leaving());
    assert_eq!(running.end().code(), Some(0));
    assert!(agent.reasons().contains("cmd-exit"));
}

/// The SIGTERM of a machine that goes down, with `systemctl` saying so.
#[cfg(target_os = "linux")]
#[test]
fn a_stop_with_the_system_is_told() {
    let agent = Agent::new();
    agent.write("bin/systemctl", "#!/bin/sh\necho stopping\nexit 1\n");
    crate::agent::set_mode(&agent.at("bin/systemctl"), 0o755);
    let path = format!("{}:/usr/bin:/bin", agent.at("bin").display());
    let running = agent.start_by(agent.in_foreground().env("PATH", path));
    running.stop();
    let reasons = agent.reasons();
    assert!(reasons.contains("system-shutdown"), "{reasons}");
    let log = agent.log();
    let line = log
        .lines()
        .find(|line| line.contains("NETDATA SHUTDOWN: initializing"))
        .unwrap();
    assert!(line.contains("02f47d350af5449197bf7a95b605a468"), "{line}");
    assert!(line.contains("level=notice"), "{line}");
}

#[test]
fn a_start_that_failed_is_told() {
    let agent = Agent::new();
    fs::remove_dir(agent.at("web")).unwrap();
    let failing = agent.spawn(&mut agent.in_foreground());
    assert_eq!(failing.end().code(), Some(1));
    fs::create_dir(agent.at("web")).unwrap();
    let said = agent.next_start();
    assert!(said.contains("fatal on start"), "{said}");
}

#[test]
fn the_guid_stays_and_a_damaged_one_comes_back_from_the_status_file() {
    let agent = Agent::new();
    agent.start().stop();
    let guid = agent.guid();
    assert_eq!(guid.len(), 36);
    agent.start().stop();
    assert_eq!(agent.guid(), guid);

    let file = "lib/registry/netdata.public.unique.id";
    fs::remove_file(agent.at(file)).unwrap();
    agent.write(file, "damaged");
    agent.start().stop();
    assert_eq!(agent.guid(), guid);
}

/// Answers one request if one has come, and gives what it said.
fn one_report(listener: &TcpListener) -> Option<String> {
    listener.set_nonblocking(true).unwrap();
    let (mut stream, _) = listener.accept().ok()?;
    stream.set_nonblocking(false).unwrap();
    stream.set_read_timeout(Some(LIMIT)).unwrap();
    let mut request = Vec::new();
    let mut buffer = [0; 8192];
    loop {
        let text = String::from_utf8_lossy(&request).into_owned();
        if let Some((head, body)) = text.split_once("\r\n\r\n") {
            let length = head
                .lines()
                .find_map(|l| {
                    l.to_ascii_lowercase()
                        .strip_prefix("content-length: ")?
                        .parse()
                        .ok()
                })
                .unwrap_or(0usize);
            if body.len() >= length {
                break;
            }
        }
        let n = stream.read(&mut buffer).unwrap();
        assert!(n > 0, "the report ended early");
        request.extend_from_slice(&buffer[..n]);
    }
    stream
        .write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 0\r\nConnection: close\r\n\r\n")
        .unwrap();
    Some(String::from_utf8(request).unwrap())
}

#[test]
fn a_crash_is_reported_once_when_the_user_allows_it() {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let url = format!("http://{}/events", listener.local_addr().unwrap());
    let crash = |agent: &Agent| {
        let running = agent.start();
        running.signal(Signal::SIGSEGV);
        running.end();
    };

    let silent = Agent::with_reports("off", &url);
    crash(&silent);
    silent.start().stop();
    assert!(one_report(&listener).is_none());

    let agent = Agent::with_reports("crashes", &url);
    crash(&agent);
    assert!(one_report(&listener).is_none());
    for expected in [true, false] {
        // it is not ready before its report was answered
        let running = agent.spawn(&mut agent.in_foreground());
        let mut report = None;
        wait_until("the daemon to be ready", || {
            report = report.take().or_else(|| one_report(&listener));
            agent.is_ready()
        });
        running.stop();
        assert_eq!(report.is_some(), expected);
        if let Some(report) = report {
            assert!(report.starts_with("POST /events"), "{report}");
            assert!(report.contains("deadly signal"), "{report}");
        }
    }
}
