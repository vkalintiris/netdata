// SPDX-License-Identifier: GPL-3.0-or-later
//! What the daemon makes of its process and its files at the start, and when it refuses to start.

use std::{fs, os::unix::fs::MetadataExt, path::Path};

use crate::agent::Agent;

#[test]
fn its_files_have_their_modes() {
    let agent = Agent::new();
    let running = agent.start();
    for (name, mode) in [
        ("lib/registry/netdata.public.unique.id", 0o444),
        ("cache/netdata-meta.db", 0o640),
        ("cache/context-meta.db", 0o640),
        ("run/netdata.pid", 0o644),
        ("run/netdata.pipe", 0o770),
        ("lib/cloud.d", 0o770),
    ] {
        let found = fs::metadata(agent.at(name)).unwrap().mode() & 0o777;
        assert_eq!(found, mode, "{name} has {found:o}");
    }
    running.stop();
}

#[test]
fn a_second_daemon_does_not_touch_the_first() {
    let agent = Agent::new();
    let running = agent.start();
    let status = agent.text("lib/status-netdata.json");
    let second = agent.spawn(&mut agent.in_foreground());
    assert_eq!(second.end().code(), Some(1));
    assert_eq!(agent.text("lib/status-netdata.json"), status);
    assert!(agent.is_ready());
    running.stop();
}

/// Whether a process has `file` open under a number.
fn has_open(agent: &Agent, pid: u32, number: i32, file: &str) -> bool {
    if cfg!(target_os = "linux") {
        let link = fs::read_link(format!("/proc/{pid}/fd/{number}"));
        return link.is_ok_and(|target| target == Path::new(file));
    }
    let list = |program: &str, arguments: &str| {
        let mut command = agent.command(program);
        command.args(arguments.split_whitespace());
        let output = command.stdout(std::process::Stdio::piped()).output();
        let output = output.unwrap();
        let text = String::from_utf8(output.stdout).unwrap();
        (output.status.code(), text)
    };
    if cfg!(target_os = "macos") {
        let (code, text) = list("/usr/sbin/lsof", &format!("-a -p {pid} -d {number} -F n"));
        // it ends with 1 when there is none
        assert!(!text.is_empty() || code == Some(1));
        return text
            .lines()
            .any(|line| line.strip_prefix('n') == Some(file));
    }
    let (code, text) = list("procstat", &format!("-h files {pid}"));
    assert_eq!(code, Some(0));
    text.lines().any(|line| {
        let words: Vec<&str> = line.split_whitespace().collect();
        words.get(2) == Some(&number.to_string().as_str()) && words.last() == Some(&file)
    })
}

#[test]
fn open_files_of_the_caller_are_closed_unless_it_keeps_them() {
    let agent = Agent::new();
    for (keep, open) in [("", false), ("-W keepopenfds", true)] {
        let running = agent.start_by(&mut agent.by_shell("exec 7</dev/null", keep));
        let kept = has_open(&agent, running.pid(), 7, "/dev/null");
        assert_eq!(kept, open, "'{keep}'");
        running.stop();
    }
}

/// Without room for its threads the daemon ends, and says why. FreeBSD counts of a stack only what was used.
#[cfg(target_os = "linux")]
#[test]
fn a_daemon_that_cannot_start_its_threads_ends() {
    let agent = Agent::new();
    // eight workers with 1 GiB of stack each do not fit into 4 GiB
    agent.configure("[global]\n cpu cores = 8\n pthread stack size = 1GiB\n");
    let running = agent.spawn(&mut agent.by_shell("ulimit -v 4194304 || exit 9", ""));
    assert_eq!(running.end().code(), Some(1), "{}", agent.log());
    let log = agent.log();
    assert!(
        log.contains("Cannot start the threads of the daemon"),
        "{log}"
    );
}

/// The limit that a program gets by default is far too low for a parent.
#[cfg(target_os = "macos")]
#[test]
fn it_may_open_as_many_files_as_the_kernel_lets_a_process() {
    let agent = Agent::new();
    let running = agent.start_by(&mut agent.by_shell("ulimit -S -n 256", ""));
    let (_, hard) = nd_sys::open_files_limits().unwrap();
    // a quarter of them
    let sockets = format!("web server max sockets = {}", hard / 4);
    let (_, conf) = agent.get("/netdata.conf");
    assert!(conf.contains(&sockets), "{sockets}\n{conf}");
    let log = agent.log();
    let said = format!("allowed file descriptors: soft = 256, max = {hard}");
    assert!(log.contains(&said), "{log}");
    assert!(!log.contains("setrlimit"), "{log}");
    running.stop();
}

/// A process has no scheduling policy there, so the nice level counts without one.
#[cfg(target_os = "macos")]
#[test]
fn the_nice_level_is_as_configured() {
    let agent = Agent::new();
    agent.configure("[global]\n process nice level = 7\n");
    let own = nd_sys::nice_level();
    let running = agent.start();
    // SAFETY: only numbers
    let level = unsafe { libc::getpriority(libc::PRIO_PROCESS, running.pid()) };
    // the daemon goes no higher, and the test itself may run with a high level
    assert_eq!(level, (own + 7).min(19));
    running.stop();
}
