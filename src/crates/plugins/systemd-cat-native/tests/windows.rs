// SPDX-License-Identifier: GPL-3.0-or-later
//! What the program does on Windows where it differs. Uploads are in `remote.rs`.
#![cfg(windows)]

#[allow(dead_code)]
mod support;

use support::run;

fn stderr(output: &std::process::Output) -> String {
    String::from_utf8_lossy(&output.stderr).into_owned()
}

#[test]
fn there_is_no_journal_of_the_host() {
    for arguments in [&[][..], &["--namespace=netdata"], &["--socket=C:\\x"]] {
        let output = run(arguments, &[], b"MESSAGE=x\n");
        assert_eq!(output.status.code(), Some(1), "{arguments:?}");
        let said = stderr(&output);
        assert!(said.contains("no systemd journal on Windows"), "{said}");
    }
}

#[test]
fn a_script_logs_to_stderr_when_netdata_says_so() {
    let output = run(
        &["--log-as-netdata"],
        &[("NETDATA_LOG_METHOD", "stderr")],
        b"ND_LOG_SOURCE=health\r\nMESSAGE=a\\nb\r\n\r\n",
    );
    assert!(output.status.success(), "{output:?}");
    let line = stderr(&output);
    assert!(line.starts_with("time="), "{line}");
    assert!(line.contains(" source=health "), "{line}");
    assert!(line.ends_with(" msg=\"a\\nb\"\n"), "{line}");
}

/// A machine has Netdata's publisher of events or it does not; the line is not lost in either.
#[test]
fn a_script_logs_to_the_event_log_or_says_why_not() {
    let output = run(
        &["--log-as-netdata"],
        &[("NETDATA_LOG_METHOD", "etw")],
        b"MESSAGE=event\n",
    );
    assert!(output.status.success(), "{output:?}");
    let said = stderr(&output);
    let publisher = std::process::Command::new("wevtutil")
        .args(["gp", "Netdata"])
        .output()
        .expect("wevtutil");
    if publisher.status.success() {
        assert!(said.is_empty() || said.contains("msg=event"), "{said}");
    } else {
        assert!(said.contains("Cannot open the event log"), "{said}");
        assert!(said.contains("msg=event"), "{said}");
    }
}

#[test]
fn lines_of_windows_end_their_entries() {
    let (address, uploads) = support::server(202, None);
    let url = format!("--url={address}");
    let output = run(&[&url], &[], b"MESSAGE=one\r\n\r\nMESSAGE=two\r\n");
    assert!(output.status.success(), "{output:?}");
    let upload = uploads
        .recv_timeout(std::time::Duration::from_secs(10))
        .expect("an upload");
    let body = String::from_utf8_lossy(&upload.body).into_owned();
    assert!(!body.contains('\r'), "{body:?}");
    let entries: Vec<&str> = body.split_terminator("\n\n").collect();
    assert_eq!(entries.len(), 2, "{body:?}");
}
