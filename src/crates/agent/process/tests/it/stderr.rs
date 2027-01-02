// SPDX-License-Identifier: GPL-3.0-or-later
//! What children write to stderr: the lines, and how those that write too much are slowed down.

use std::time::{Duration, Instant};

use nd_process::{Command, Grace, Sent, StderrKind, StderrLimits};
use nd_test::{LIMIT, in_time_async, wait_until_async};

use crate::support::spawner_with;

#[tokio::test]
async fn lines_are_cut_cleaned_and_logged_with_the_name_of_the_child() {
    let (spawner, log) = spawner_with(StderrLimits {
        line_max: 8,
        lines: 100,
        period: Duration::from_secs(60),
    });
    let mut c =
        Command::shell(r#"printf 'one\n\n   \nbin\000\001ary\n12345678\n123456789\nlast' >&2"#);
    c.stderr(nd_process::Stderr::Log("x.plugin".into()));
    let mut child = spawner.spawn(&c).unwrap();
    assert!(in_time_async("the child", child.wait()).await.success());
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
    assert!(in_time_async("the child", child.wait()).await.success());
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
        assert!(in_time_async("the child", child.wait()).await.success());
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
    wait_until_async("the limit", || log.0.lock().unwrap().len() >= 30).await;
    // time in which a fault would show: it is not read any more
    tokio::time::sleep(Duration::from_millis(300)).await;
    let read = log.0.lock().unwrap().len();
    assert!(read < 200, "{read}");
    // it can still be stopped
    let patient = Grace {
        term: LIMIT,
        ..Grace::default()
    };
    let ended = child.stop(patient).await;
    assert_eq!(ended.sent, Sent::Term);
    let lines = log.0.lock().unwrap();
    assert!(lines.iter().all(|l| l.1.len() <= 3 * 8 * 1024));
}
