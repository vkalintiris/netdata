// SPDX-License-Identifier: GPL-3.0-or-later
//! A child has nothing of the daemon that it was not given: no descriptor, no blocked or ignored signal, and a process group
//! of its own. Each system has its own way to look.

use std::os::fd::AsRawFd as _;
#[cfg(target_os = "macos")]
use std::os::unix::process::ExitStatusExt as _;

use nd_process::{Command, Signal};

use crate::support::{output, spawner};

/// What `procstat` tells of a process is not the same as the files below.
#[cfg(target_os = "linux")]
#[tokio::test]
async fn a_child_has_nothing_of_the_daemon() {
    let spawner = spawner();
    // what a daemon may have: a descriptor without close-on-exec, and blocked signals
    let leak = std::fs::File::open("/etc/hostname").unwrap();
    let inherited = nix::fcntl::fcntl(&leak, nix::fcntl::FcntlArg::F_DUPFD(100)).unwrap();
    assert!(inherited >= 100 && leak.as_raw_fd() < 100);
    let mut mask = nix::sys::signal::SigSet::empty();
    mask.add(Signal::SIGTERM);
    mask.add(Signal::SIGUSR1);
    mask.thread_block().unwrap();

    // cat reads its own /proc files, so that no shell changes what is shown
    let mut status = Command::new("cat");
    status.args(["/proc/self/status", "/proc/self/stat"]);
    let text = output(&spawner, status).await;
    mask.thread_unblock().unwrap();
    for line in text
        .lines()
        .filter(|l| l.starts_with("SigBlk") || l.starts_with("SigIgn"))
    {
        assert!(line.ends_with("0000000000000000"), "{line}");
    }
    let stat: Vec<&str> = text.lines().last().unwrap().split(' ').collect();
    assert_eq!(stat[0], stat[4], "the child leads its process group");

    let mut list = Command::new("ls");
    list.arg("/proc/self/fd");
    // 3 is the directory that ls reads
    assert_eq!(output(&spawner, list).await, "0\n1\n2\n3\n");
}

#[cfg(target_os = "freebsd")]
#[tokio::test]
async fn a_child_has_nothing_of_the_daemon() {
    let spawner = spawner();
    let leak = std::fs::File::open("/etc/passwd").unwrap();
    let inherited = nix::fcntl::fcntl(&leak, nix::fcntl::FcntlArg::F_DUPFD(100)).unwrap();
    assert!(inherited >= 100 && leak.as_raw_fd() < 100);
    let mut mask = nix::sys::signal::SigSet::empty();
    mask.add(Signal::SIGTERM);
    mask.add(Signal::SIGUSR1);
    mask.thread_block().unwrap();
    // the blocked and the ignored signals, the process and its group, and the descriptors; the shell adds nothing
    let script = "exec ps -o sigmask= -o sigignore= -o pid= -o pgid= -p $$";
    let text = output(&spawner, Command::shell(script)).await;
    let files = output(&spawner, Command::shell("exec procstat -h files $$")).await;
    mask.thread_unblock().unwrap();
    let words: Vec<&str> = text.split_whitespace().collect();
    assert_eq!(words[0], "0", "{text}");
    // the signals that nobody gets without asking for them: URG, CHLD, IO, WINCH and INFO
    let ignored = u64::from_str_radix(words[1], 16).unwrap();
    assert_eq!(ignored & !0x1848_8000, 0, "{text}");
    assert_eq!(words[2], words[3], "the child leads its process group");
    let numbers = files
        .lines()
        .filter_map(|line| line.split_whitespace().nth(2)?.parse().ok());
    assert!(numbers.clone().any(|fd: i32| fd == 0), "{files}");
    assert!(!numbers.clone().any(|fd| fd >= 100), "{files}");
}

#[cfg(target_os = "macos")]
#[tokio::test]
async fn a_child_has_nothing_of_the_daemon() {
    let spawner = spawner();
    let leak = std::fs::File::open("/etc/passwd").unwrap();
    let inherited = nix::fcntl::fcntl(&leak, nix::fcntl::FcntlArg::F_DUPFD(100)).unwrap();
    assert!(inherited >= 100 && leak.as_raw_fd() < 100);
    for stderr in [nd_process::Stderr::Null, nd_process::Stderr::Inherit] {
        let mut list = Command::new("ls");
        list.arg("/dev/fd").stderr(stderr);
        // 3 is the directory that ls reads
        assert_eq!(output(&spawner, list).await, "0\n1\n2\n3\n");
    }
    let child = spawner.spawn(&Command::shell("sleep 60")).unwrap();
    let pid = nix::unistd::Pid::from_raw(child.id() as i32);
    let group = nix::unistd::getpgid(Some(pid)).unwrap();
    assert_eq!(group, pid, "the child leads its process group");

    // nothing tells the signals of a process that are blocked or ignored, so each has to work; the runtime of Rust ignores PIPE
    let mut mask = nix::sys::signal::SigSet::empty();
    mask.add(Signal::SIGTERM);
    mask.thread_block().unwrap();
    let mut children = Vec::new();
    for signal in [Signal::SIGTERM, Signal::SIGPIPE] {
        let kill = format!("kill -s {} $$", signal.as_str().trim_start_matches("SIG"));
        children.push((signal, spawner.spawn(&Command::shell(kill)).unwrap()));
    }
    mask.thread_unblock().unwrap();
    for (signal, mut child) in children {
        let status = child.wait().await.status.unwrap();
        assert_eq!(status.signal(), Some(signal as i32));
    }
}
