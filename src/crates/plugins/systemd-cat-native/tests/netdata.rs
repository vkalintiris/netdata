// SPDX-License-Identifier: GPL-3.0-or-later
//! The program logging as Netdata does, fed like the shell scripts feed it.
// a journal is of Unix: `windows.rs` has what is tested there
#![cfg(unix)]

#[allow(dead_code)]
mod support;

use support::{Journal, run};

/// What `alarm-notify.sh` sends, with invented values.
const NOTIFICATION: &[u8] = b"INVOCATION_ID=00000000000000000000000000000001
SYSLOG_IDENTIFIER=alarm-notify.sh
PRIORITY=6
THREAD_TAG=alarm-notify
ND_LOG_SOURCE=health
ND_NIDL_NODE=node1
ND_ALERT_NAME=disk_full
ND_ALERT_VALUE=
ND_REQUEST='alarm-notify.sh' 'test'
MESSAGE_ID=6db0018e83e34320ae2a659d78019fb7
MESSAGE=[ALERT NOTIFICATION]: sent\\nto two

";

#[test]
fn a_notification_reaches_the_journal_with_its_fields() {
    let directory = tempfile::tempdir().unwrap();
    let journal = Journal::new(directory.path());
    let env = [
        ("NETDATA_LOG_METHOD", "journal"),
        ("NETDATA_SYSTEMD_JOURNAL_PATH", journal.path()),
    ];
    let output = run(&["--log-as-netdata"], &env, NOTIFICATION);
    assert!(output.status.success(), "{output:?}");
    let entry = String::from_utf8_lossy(&journal.receive()).into_owned();
    for field in [
        "SYSLOG_IDENTIFIER=alarm-notify.sh\n",
        "ND_LOG_SOURCE=health\n",
        "ND_ALERT_NAME=disk_full\n",
        "PRIORITY=6\n",
        "INVOCATION_ID=00000000000000000000000000000001\n",
        "[ALERT NOTIFICATION]: sent\nto two\n",
        "TID=",
    ] {
        assert!(entry.contains(field), "{field:?} in {entry:?}");
    }
    assert!(!entry.contains("ND_ALERT_VALUE"), "{entry:?}");
    assert!(journal.is_empty());
}

/// Reads the log of the machine, which takes seconds and an administrator, and which `log` does
/// not do inside a sandbox: run it with `--ignored`.
#[test]
#[ignore = "reads the log of this Mac"]
#[cfg(target_os = "macos")]
fn syslog_reaches_the_log_of_macos() {
    let marker = format!("netdata-test-{}", std::process::id());
    let output = run(
        &["-N"],
        &[("NETDATA_LOG_METHOD", "syslog")],
        format!("MESSAGE={marker}\n").as_bytes(),
    );
    assert!(
        output.status.success() && output.stderr.is_empty(),
        "{output:?}"
    );
    let predicate = format!("process == 'systemd-cat-native' AND eventMessage CONTAINS '{marker}'");
    let found = (0..10).any(|_| {
        std::thread::sleep(std::time::Duration::from_secs(1));
        let log = std::process::Command::new("/usr/bin/log")
            .args(["show", "--info", "--last", "1m", "--predicate", &predicate])
            .output()
            .expect("log runs");
        String::from_utf8_lossy(&log.stdout).contains(&marker)
    });
    assert!(found, "{marker} is not in the log");
}

#[test]
fn without_the_environment_of_netdata_it_is_logfmt_on_stderr() {
    let output = run(&["-N"], &[], b"MESSAGE=hello world\n");
    assert!(output.status.success());
    let line = String::from_utf8(output.stderr).unwrap();
    assert!(line.starts_with("time="), "{line}");
    assert!(
        line.contains(" comm=systemd-cat-native source=collector level=info tid="),
        "{line}"
    );
    assert!(line.ends_with(" msg=\"hello world\"\n"), "{line}");
}

#[test]
fn the_level_of_netdata_filters_and_the_format_applies() {
    let env = [
        ("NETDATA_LOG_LEVEL", "error"),
        ("NETDATA_LOG_FORMAT", "json"),
    ];
    let input = b"PRIORITY=6\nMESSAGE=quiet\n\nPRIORITY=3\nMESSAGE=loud\n\n";
    let output = run(&["-N"], &env, input);
    assert!(output.status.success());
    let lines = String::from_utf8(output.stderr).unwrap();
    assert_eq!(lines.lines().count(), 1, "{lines}");
    assert!(lines.contains("\"level\":3") && lines.contains("\"msg\":\"loud\""));
}

#[test]
fn what_is_not_a_field_of_netdata_is_reported_and_dropped() {
    let output = run(&["-N"], &[], b"FOO=1\nplain\nMESSAGE=m\n\n");
    let lines = String::from_utf8(output.stderr).unwrap();
    assert!(
        lines.contains("Field 'FOO' is not a Netdata field"),
        "{lines}"
    );
    assert!(lines.contains("does not contain an = sign"), "{lines}");
    assert!(lines.lines().last().unwrap().ends_with("msg=m"), "{lines}");
}

#[test]
fn many_lines_are_cut_off_and_an_empty_input_is_a_failure() {
    let input = b"MESSAGE=again\n\n".repeat(5);
    let output = run(&["-N"], &[("NETDATA_ERRORS_PER_PERIOD", "2")], &input);
    assert!(output.status.success());
    let lines = String::from_utf8(output.stderr).unwrap();
    assert_eq!(lines.lines().count(), 3, "{lines}");
    assert!(lines.contains("LOG FLOOD PROTECTION"));
    assert_eq!(run(&["-N"], &[], b"\n").status.code(), Some(1));
}

#[test]
fn a_name_that_is_empty_or_has_a_control_character_is_reported_once() {
    let output = run(&["-N"], &[], b"=x\nMESSAGE\r=y\nMESSAGE=m\n\n");
    assert!(output.status.success());
    let lines = String::from_utf8(output.stderr).unwrap();
    assert_eq!(lines.lines().count(), 2, "{lines}");
    assert!(lines.contains("names that journald refuses"), "{lines}");
}
