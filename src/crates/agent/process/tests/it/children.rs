// SPDX-License-Identifier: GPL-3.0-or-later
//! Starting and stopping a child.

use std::os::unix::process::ExitStatusExt as _;

use nd_process::{Command, Grace, RunError, Sent, Signal, Stdout};
use nd_test::{LIMIT, in_time_async, wait_until_async};
use tokio::io::AsyncReadExt as _;

use crate::support::{alive, exists, impatient, limits, output, pids, spawner};

#[tokio::test]
async fn a_child_gets_its_arguments_and_environment() {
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
    let stdout = child.stdout.as_mut().unwrap();
    in_time_async("the first line", stdout.read_exact(&mut first))
        .await
        .unwrap();
    assert_eq!(&first, b"hello\n");
    let patient = Grace {
        eof: LIMIT,
        ..Grace::default()
    };
    let ended = child.stop(patient).await;
    assert!(ended.success() && ended.sent == Sent::Nothing, "{ended}");
    assert!(!exists(pid));
}

#[tokio::test]
async fn output_written_while_stopping_is_drained() {
    let spawner = spawner();
    // more than a pipe holds: the child can only exit when it is read
    let mut c = Command::shell("read x; head -c 1000000 /dev/zero; exit 3");
    c.stdin_pipe().stdout(Stdout::Pipe);
    let patient = Grace {
        eof: LIMIT,
        ..Grace::default()
    };
    let ended = spawner.spawn(&c).unwrap().stop(patient).await;
    assert_eq!(ended.status.unwrap().code(), Some(3));
    assert_eq!(ended.sent, Sent::Nothing);
}

#[tokio::test]
async fn sigterm_then_sigkill_and_the_whole_group() {
    let spawner = spawner();
    let dir = tempfile::tempdir().unwrap();
    // the first ends when it is asked to, however long that takes
    let patient = Grace {
        term: LIMIT,
        ..impatient()
    };
    for (script, grace, signal, sent) in [
        (
            "sleep 180 & echo $$ $! >F; wait",
            patient,
            Signal::SIGTERM,
            Sent::Term,
        ),
        (
            "trap '' TERM; sleep 180 & echo $$ $! >F; wait",
            impatient(),
            Signal::SIGKILL,
            Sent::Kill,
        ),
    ] {
        let file = dir.path().join(format!("{sent:?}"));
        let c = Command::shell(script.replace('F', file.to_str().unwrap()));
        let child = spawner.spawn(&c).unwrap();
        let group = pids(&file, 2).await;
        let ended = child.stop(grace).await;
        assert_eq!(ended.status.unwrap().signal(), Some(signal as i32));
        assert_eq!(ended.sent, sent);
        assert!(!exists(group[0]), "no zombie");
        wait_until_async("the grandchild", || !alive(group[1])).await;
    }
}

#[tokio::test]
async fn closed_output_does_not_mean_ended() {
    let spawner = spawner();
    let mut c = Command::shell("exec >&- 2>&-; trap '' TERM; sleep 180");
    c.stdin_pipe().stdout(Stdout::Pipe);
    let mut child = spawner.spawn(&c).unwrap();
    let pid = child.id() as i32;
    let mut all = Vec::new();
    let stdout = child.stdout.as_mut().unwrap();
    in_time_async("the end of stdout", stdout.read_to_end(&mut all))
        .await
        .unwrap();
    assert!(alive(pid));
    let ended = child.stop(impatient()).await;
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
    let c = Command::shell(format!("sleep 180 & echo $! >{path}; echo done"));
    assert_eq!(output(&spawner, c).await, "done\n");
    let left = pids(&file, 1).await;
    wait_until_async("the grandchild", || !alive(left[0])).await;

    std::fs::remove_file(&file).unwrap();
    let c = Command::shell(format!("sleep 180 & echo $$ $! >{path}; wait"));
    let child = spawner.spawn(&c).unwrap();
    let group = pids(&file, 2).await;
    drop(child);
    wait_until_async("the dropped group", || {
        !exists(group[0]) && !alive(group[1])
    })
    .await;
}
