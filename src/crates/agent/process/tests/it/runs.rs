// SPDX-License-Identifier: GPL-3.0-or-later
//! Programs that run once: their output, the limits, and what they leave in the background.

use std::time::Duration;

use nd_process::{Command, Limits, Pool, RunError, Signal};
use nd_test::{LIMIT, in_time_async, wait_until_async};

use crate::support::{alive, exists, limits, spawner};

/// Runs a script whose end nobody can wait for, until its time is up, and gives the process that it told about in the file
/// `F`. Tried again when a busy machine did not get that far in the time.
async fn told_before_the_deadline(script: &str, prepare: impl Fn(&mut Command)) -> i32 {
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("pid");
    let mut command = Command::shell(script.replace('F', file.to_str().unwrap()));
    prepare(&mut command);
    let short = Limits {
        timeout: Duration::from_millis(500),
        ..limits()
    };
    loop {
        let spawner = spawner();
        let run = spawner.run(command.clone(), short);
        let result = in_time_async("the end of the run", run).await;
        assert!(matches!(result, Err(RunError::Deadline)));
        let told = std::fs::read_to_string(&file).unwrap_or_default();
        if let Ok(pid) = told.trim().parse() {
            return pid;
        }
    }
}

#[tokio::test]
async fn the_output_must_stay_below_its_limit() {
    let spawner = spawner();
    let small = Limits {
        max_output: 16,
        ..limits()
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
}

#[tokio::test]
async fn a_failure_keeps_its_output_and_code() {
    let script = Command::shell("printf '\\0\\377'; exit 7");
    let failed = spawner().run(script, limits()).await.unwrap();
    assert_eq!(failed.stdout, [0, 255]);
    assert_eq!(failed.ended.status.unwrap().code(), Some(7));
}

#[tokio::test]
async fn at_the_deadline_a_program_is_killed_and_reaped() {
    let pid = told_before_the_deadline("trap '' TERM; echo $$ >F; sleep 180", |_| {}).await;
    assert!(!exists(pid));
}

/// A process outside the group keeps the pipe open: the time limit still holds.
#[tokio::test]
async fn a_process_that_left_the_group_does_not_hold_up_the_deadline() {
    // releases of FreeBSD before 15 have no `setsid`, nor has macOS, whose shell can at least give it a group of its own
    const NEW_GROUP: &str = if cfg!(target_os = "freebsd") {
        "daemon"
    } else if cfg!(target_os = "macos") {
        "set -m;"
    } else {
        "setsid"
    };
    let script = format!("{NEW_GROUP} sh -c 'echo $$ >F; exec sleep 180' & sleep 0.2");
    let escaped = told_before_the_deadline(&script, |_| {}).await;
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
async fn a_script_may_leave_a_sender_in_the_background() {
    let dir = tempfile::tempdir().unwrap();
    let (go, sent) = (dir.path().join("go"), dir.path().join("sent"));
    let script = format!(
        // not for ever, should the test end before it says "go"
        "(while [ -d {} ] && [ ! -e {} ]; do sleep 0.05; done; echo yes >{}) & echo started",
        dir.path().display(),
        go.display(),
        sent.display()
    );
    let mut command = Command::shell(&script);
    command.keep_background();
    // the run ends long before its own time is up, although the sender does not before it is told to
    let limits = Limits {
        timeout: LIMIT * 2,
        ..limits()
    };
    let spawner = spawner();
    let run = tokio::time::timeout(LIMIT, spawner.run(command, limits));
    let out = run.await.expect("the run waits for the sender").unwrap();
    assert!(out.ended.success());
    assert_eq!(out.stdout, b"started\n");
    std::fs::write(go, "").unwrap();
    wait_until_async("the sender", || sent.exists()).await;
}

#[tokio::test]
async fn at_the_deadline_the_background_goes_with_the_script() {
    let sender = told_before_the_deadline("sleep 180 & echo $! >F; sleep 180", |command| {
        command.keep_background();
    })
    .await;
    wait_until_async("the end of the sender", || !alive(sender)).await;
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
        // on a busy machine the script itself may need longer than that, but not each time
        let mut tries = 0;
        let out = loop {
            match spawner.run(command.clone(), short).await {
                Err(RunError::Deadline) if tries < 20 => tries += 1,
                result => break result.unwrap(),
            }
        };
        assert!(out.ended.success(), "{}", out.ended);
        assert_eq!(out.stdout, b"done\n");
    }
}
