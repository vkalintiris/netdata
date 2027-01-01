// SPDX-License-Identifier: GPL-3.0-or-later
//! Starting, stopping and running real processes.

#![cfg(unix)]

mod common;

use std::os::fd::AsRawFd as _;
use std::os::unix::process::ExitStatusExt as _;
use std::time::{Duration, Instant};

use common::*;
use nd_process::{
    Command, Grace, Limits, Pool, RunError, Sent, Signal, StderrKind, StderrLimits, Stdout,
};
use tokio::io::AsyncReadExt as _;

fn quick() -> Grace {
    Grace {
        eof: Duration::from_millis(300),
        term: Duration::from_millis(300),
    }
}

/// What `procstat` tells of a process is not the same as the files below.
#[cfg(target_os = "linux")]
#[tokio::test]
async fn a_child_starts_clean() {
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
async fn a_child_starts_clean() {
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
async fn a_child_starts_clean() {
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

#[tokio::test]
async fn arguments_and_environment() {
    let spawner = spawner();
    let mut c = Command::new("/bin/sh");
    c.args([
        "-c",
        r#"printf '%s|%s|%s' "$1" "$ND_A" "${HOME-unset}""#,
        "x",
        "a b",
    ])
    .env_clear()
    .env("ND_A", "1")
    .env("ND_A", "2");
    assert_eq!(output(&spawner, c).await, "a b|2|unset");

    let mut c = Command::shell("printf %s \"$HOME\"");
    c.env("ND_B", "1");
    assert_eq!(output(&spawner, c).await, std::env::var("HOME").unwrap());

    let missing = Command::new("/nonexistent/program");
    assert!(matches!(
        spawner.run(missing, limits()).await,
        Err(RunError::Spawn(_))
    ));
}

#[tokio::test]
async fn end_of_stdin_is_enough_for_a_polite_child() {
    let spawner = spawner();
    let mut c = Command::shell("cat; echo bye");
    c.stdin_pipe().stdout(Stdout::Pipe);
    let mut child = spawner.spawn(&c).unwrap();
    let pid = child.id() as i32;
    child
        .stdin
        .clone()
        .unwrap()
        .write_all(b"hello\n")
        .await
        .unwrap();
    let mut first = [0; 6];
    child
        .stdout
        .as_mut()
        .unwrap()
        .read_exact(&mut first)
        .await
        .unwrap();
    assert_eq!(&first, b"hello\n");
    let ended = child.stop(quick()).await;
    assert!(ended.success() && ended.sent == Sent::Nothing, "{ended}");
    assert!(!exists(pid));
}

#[tokio::test]
async fn output_written_while_stopping_is_drained() {
    let spawner = spawner();
    // more than a pipe holds: the child can only exit when it is read
    let mut c = Command::shell("read x; head -c 1000000 /dev/zero; exit 3");
    c.stdin_pipe().stdout(Stdout::Pipe);
    let ended = spawner.spawn(&c).unwrap().stop(Grace::default()).await;
    assert_eq!(ended.status.unwrap().code(), Some(3));
    assert_eq!(ended.sent, Sent::Nothing);
}

#[tokio::test]
async fn sigterm_then_sigkill_and_the_whole_group() {
    let spawner = spawner();
    let dir = tempfile::tempdir().unwrap();
    for (script, signal, sent) in [
        (
            "sleep 60 & echo $$ $! >F; wait",
            Signal::SIGTERM,
            Sent::Term,
        ),
        (
            "trap '' TERM; sleep 60 & echo $$ $! >F; while :; do sleep 1; done",
            Signal::SIGKILL,
            Sent::Kill,
        ),
    ] {
        let file = dir.path().join(format!("{sent:?}"));
        let c = Command::shell(script.replace('F', file.to_str().unwrap()));
        let child = spawner.spawn(&c).unwrap();
        let group = pids(&file, 2).await;
        let start = Instant::now();
        let ended = child.stop(quick()).await;
        assert_eq!(ended.status.unwrap().signal(), Some(signal as i32));
        assert_eq!(ended.sent, sent);
        assert!(start.elapsed() < Duration::from_secs(5));
        assert!(!exists(group[0]), "no zombie");
        wait_until("the grandchild", || !alive(group[1])).await;
    }
}

#[tokio::test]
async fn closed_output_does_not_mean_ended() {
    let spawner = spawner();
    let mut c = Command::shell("exec >&- 2>&-; trap '' TERM; while :; do sleep 1; done");
    c.stdin_pipe().stdout(Stdout::Pipe);
    let mut child = spawner.spawn(&c).unwrap();
    let pid = child.id() as i32;
    let mut all = Vec::new();
    child
        .stdout
        .as_mut()
        .unwrap()
        .read_to_end(&mut all)
        .await
        .unwrap();
    assert!(alive(pid));
    let ended = child.stop(quick()).await;
    assert_eq!(ended.sent, Sent::Kill);
    assert!(!exists(pid));
}

#[tokio::test]
async fn what_a_child_leaves_behind_dies_with_it_and_dropping_kills() {
    let spawner = spawner();
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("p");
    let path = file.to_str().unwrap();
    // the grandchild holds stdout, which would keep the run from ending
    let c = Command::shell(format!("sleep 60 & echo $! >{path}; echo done"));
    assert_eq!(output(&spawner, c).await, "done\n");
    let left = pids(&file, 1).await;
    wait_until("the grandchild", || !alive(left[0])).await;

    std::fs::remove_file(&file).unwrap();
    let c = Command::shell(format!("sleep 60 & echo $$ $! >{path}; wait"));
    let child = spawner.spawn(&c).unwrap();
    let group = pids(&file, 2).await;
    drop(child);
    wait_until("the dropped group", || {
        !exists(group[0]) && !alive(group[1])
    })
    .await;
}

#[tokio::test]
async fn run_once_limits() {
    let spawner = spawner();
    let small = Limits {
        timeout: Duration::from_millis(500),
        max_output: 16,
    };
    let fifteen = spawner
        .run(Command::shell("printf %015d 1"), small)
        .await
        .unwrap();
    assert_eq!(fifteen.stdout.len(), 15);
    for script in ["printf %016d 1", "yes", "trap '' PIPE; yes"] {
        let result = spawner.run(Command::shell(script), small).await;
        assert!(matches!(result, Err(RunError::TooLong)), "{script}");
    }
    let failed = spawner
        .run(Command::shell("printf '\\0\\377'; exit 7"), small)
        .await
        .unwrap();
    assert_eq!(failed.stdout, [0, 255]);
    assert_eq!(failed.ended.status.unwrap().code(), Some(7));

    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("p");
    let script = format!("trap '' TERM; echo $$ >{}; sleep 60", file.display());
    let result = spawner.run(Command::shell(script), small).await;
    assert!(matches!(result, Err(RunError::Deadline)));
    assert!(
        !exists(pids(&file, 1).await[0]),
        "killed and reaped before returning"
    );

    // releases of FreeBSD before 15 have no `setsid`, nor has macOS, whose shell can at least give it a group of its own
    const NEW_GROUP: &str = if cfg!(target_os = "freebsd") {
        "daemon"
    } else if cfg!(target_os = "macos") {
        "set -m;"
    } else {
        "setsid"
    };
    // a process outside the group keeps the pipe open: the time limit still holds
    let other = dir.path().join("o");
    let script = format!(
        "{NEW_GROUP} sh -c 'echo $$ >{}; exec sleep 5' & sleep 0.2",
        other.display()
    );
    let result = spawner.run(Command::shell(script), small).await;
    assert!(matches!(result, Err(RunError::Deadline)));
    let escaped = pids(&other, 1).await[0];
    // ours: end it, a group of its own is out of reach of the spawner
    let _ = nix::sys::signal::kill(nix::unistd::Pid::from_raw(escaped), Signal::SIGKILL);
}

#[tokio::test]
async fn many_at_once_with_a_bound() {
    let pool = Pool::new(spawner(), 4);
    let dir = tempfile::tempdir().unwrap();
    let dir_name = dir.path().to_str().unwrap();
    let runs: Vec<_> = (0..40)
        .map(|i| {
            let pool = pool.clone();
            // each counts the runs that are active beside it
            let script = format!(
                "touch {dir_name}/{i}; ls {dir_name} | wc -l; sleep 0.05; rm {dir_name}/{i}"
            );
            tokio::spawn(async move { pool.run(Command::shell(script), limits()).await })
        })
        .collect();
    let mut most = 0;
    for run in runs {
        let out = run.await.unwrap().unwrap();
        assert!(out.ended.success());
        most = most.max(
            String::from_utf8(out.stdout)
                .unwrap()
                .trim()
                .parse::<u32>()
                .unwrap(),
        );
    }
    assert!((2..=4).contains(&most), "{most}");
}

#[tokio::test]
async fn stderr_lines() {
    let (spawner, log) = spawner_with(StderrLimits {
        line_max: 8,
        lines: 100,
        period: Duration::from_secs(60),
    });
    let mut c =
        Command::shell(r#"printf 'one\n\n   \nbin\000\001ary\n12345678\n123456789\nlast' >&2"#);
    c.stderr(nd_process::Stderr::Log("x.plugin".into()));
    let child = spawner.spawn(&c).unwrap();
    let mut child = child;
    assert!(child.wait().await.success());
    let lines = log.0.lock().unwrap();
    let texts: Vec<&str> = lines.iter().map(|l| l.1.as_str()).collect();
    assert_eq!(
        texts,
        ["one", "binary", "12345678", "12345678", "9", "last"]
    );
    assert!(
        lines
            .iter()
            .all(|l| l.0 == "x.plugin" && l.2 == StderrKind::Plain)
    );
}

#[tokio::test]
async fn a_flood_on_stderr_is_slowed_down_and_kept() {
    let (spawner, log) = spawner_with(StderrLimits {
        lines: 1000,
        period: Duration::from_millis(100),
        ..StderrLimits::default()
    });
    // more than the pipe and what is read after the end of the child hold
    let mut c =
        Command::shell("i=0; while [ $i -lt 20000 ]; do echo line $i >&2; i=$((i+1)); done");
    c.stderr(nd_process::Stderr::Log("flood".into()));
    let started = Instant::now();
    let mut child = spawner.spawn(&c).unwrap();
    assert!(child.wait().await.success());
    let took = started.elapsed();
    let lines = log.0.lock().unwrap();
    assert_eq!(lines.len(), 20_000);
    assert_eq!(lines.last().unwrap().1, "line 19999");
    // but for the last 64 KiB, which wait in the pipe when the child ends
    assert!(took >= Duration::from_millis(500), "{took:?}");
}

/// The fault: lines of which nothing is logged were read as fast as they came.
#[tokio::test]
async fn empty_lines_and_binary_output_are_slowed_down_too() {
    let writes = [
        // 200,000 empty lines
        (10_000, "head -c 200000 /dev/zero | tr '\\0' '\\n' >&2"),
        // 1 MiB without a line end
        (100, "head -c 1048576 /dev/zero >&2"),
    ];
    for (lines, script) in writes {
        let (spawner, log) = spawner_with(StderrLimits {
            lines,
            period: Duration::from_millis(100),
            ..StderrLimits::default()
        });
        let mut c = Command::shell(script);
        c.stderr(nd_process::Stderr::Log("blank".into()));
        let started = Instant::now();
        let mut child = spawner.spawn(&c).unwrap();
        assert!(child.wait().await.success());
        let took = started.elapsed();
        assert!(took >= Duration::from_millis(500), "{script}: {took:?}");
        assert!(log.0.lock().unwrap().is_empty());
    }
}

#[tokio::test]
async fn an_endless_stderr_line_and_one_that_never_stops() {
    let (spawner, log) = spawner_with(StderrLimits {
        lines: 50,
        period: Duration::from_secs(60),
        ..StderrLimits::default()
    });
    let mut c = Command::shell("exec cat /dev/urandom >&2");
    c.stderr(nd_process::Stderr::Log("noise".into()));
    let child = spawner.spawn(&c).unwrap();
    // a line costs one more for each KiB, so the limit of 50 can be reached with a few lines less
    wait_until("the limit", || log.0.lock().unwrap().len() >= 30).await;
    tokio::time::sleep(Duration::from_millis(300)).await;
    // it is not read any more, and can still be stopped at once
    let read = log.0.lock().unwrap().len();
    assert!(read < 200, "{read}");
    let ended = child.stop(quick()).await;
    assert_eq!(ended.sent, Sent::Term);
    let lines = log.0.lock().unwrap();
    assert!(lines.iter().all(|l| l.1.len() <= 3 * 8 * 1024));
}

#[tokio::test]
async fn a_script_may_leave_a_sender_in_the_background() {
    let spawner = spawner();
    let dir = tempfile::tempdir().unwrap();
    let sent = dir.path().join("sent");
    let script = format!("(sleep 1; echo yes >{}) & echo started", sent.display());
    let mut command = Command::shell(&script);
    command.keep_background();
    let out = spawner.run(command, limits()).await.unwrap();
    assert!(out.ended.success());
    assert_eq!(out.stdout, b"started\n");
    assert!(!sent.exists(), "it did not wait for the sender");
    wait_until("the sender", || sent.exists()).await;

    // on the time limit it goes with the script
    let late = dir.path().join("late");
    let script = format!("(sleep 1; echo yes >{}) & sleep 60", late.display());
    let mut command = Command::shell(&script);
    command.keep_background();
    let short = Limits {
        timeout: Duration::from_millis(300),
        ..limits()
    };
    let result = spawner.run(command, short).await;
    assert!(matches!(result, Err(RunError::Deadline)));
    tokio::time::sleep(Duration::from_millis(1500)).await;
    assert!(!late.exists());
}

#[tokio::test]
async fn a_script_that_ends_close_to_the_limit_succeeded() {
    let spawner = spawner();
    // the background holds stdout, and then stderr, whose last lines delay the news of the end
    for (limit, log) in [(400, false), (150, true)] {
        let mut command = Command::shell("echo done; sleep 2 &");
        command.keep_background();
        if log {
            command.stderr(nd_process::Stderr::Log("late".into()));
        }
        let short = Limits {
            timeout: Duration::from_millis(limit),
            ..limits()
        };
        let out = spawner.run(command, short).await.unwrap();
        assert!(out.ended.success(), "{}", out.ended);
        assert_eq!(out.stdout, b"done\n");
    }
}
