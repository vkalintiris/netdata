// SPDX-License-Identifier: GPL-3.0-or-later
//! Runs the program as it is built, without setuid: what it refuses, and with which exit code. What it does as root is
//! tried in a virtual machine.

use std::process::{Command, Output, Stdio};

const NDSUDO: &str = env!("CARGO_BIN_EXE_ndsudo");

fn ndsudo(arguments: &[&str]) -> Output {
    let mut command = Command::new(NDSUDO);
    command.args(arguments).stdin(Stdio::null());
    command.output().expect("ndsudo runs")
}

fn runs_as_root() -> bool {
    nix::unistd::geteuid().is_root()
}

#[test]
fn each_refusal_has_its_exit_code() {
    let cases: [(&[&str], i32, &str); 11] = [
        (&[], 1, "a command is required"),
        (&["--test"], 1, "after --test"),
        (&["nvme-list", "a;b"], 2, "invalid characters"),
        (
            &["--test", "fail2ban-client-status-jail", "--jail", "a@b"],
            2,
            "invalid characters",
        ),
        (&["nvme-list", "stray"], 2, "no value after"),
        (
            &["--test", "powermetrics-thermal", "--sampleWindowMs", "-1"],
            2,
            "from 1 to 60000",
        ),
        (
            &["--test", "varnishstat-stats", "--instanceName", "../x"],
            2,
            "without '/'",
        ),
        (&["no-such-command"], 3, "not recognized"),
        (&["--test", "--help"], 3, "not recognized"),
        (
            &["--test", "nvme-smart-log", "--device", "-h"],
            5,
            "must not start with '-'",
        ),
        (&["--test", "nvme-smart-log"], 5, "--device is required"),
    ];
    for (arguments, code, message) in cases {
        let output = ndsudo(arguments);
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert_eq!(output.status.code(), Some(code), "{arguments:?}: {stderr}");
        assert!(stderr.contains(message), "{arguments:?}: {stderr}");
        assert!(
            !stderr.contains("Command to run"),
            "{arguments:?}: {stderr}"
        );
    }
}

#[test]
fn without_root_nothing_runs() {
    if runs_as_root() {
        return;
    }
    let output = ndsudo(&["nvme-list"]);
    assert_eq!(output.status.code(), Some(7));
    assert!(output.stdout.is_empty());
}

#[test]
fn help_shows_the_table() {
    let output = ndsudo(&["--help"]);
    let text = String::from_utf8(output.stdout).expect("text");
    assert_eq!(output.status.code(), Some(0));
    assert!(text.contains("- Command    : nvme-smart-log\n  Executables: nvme\n"));
    assert!(text.contains("  Parameters : smart-log {{device}} --output-format=json\n"));
    assert!(text.contains("  May start with '-': {{devname}}\n"));
    assert!(text.contains("For varnishstat-stats, --instanceName"));
}

#[cfg(target_os = "linux")]
mod tegrastats {
    use super::*;

    /// The pipes of stdin and stdout become descriptors 3 and 4, with `extra` redirections besides.
    fn supervised(extra: &str, arguments: &[&str]) -> Output {
        let script = format!("exec \"$0\" \"$@\" 3<&0 4>&1 {extra} </dev/null >/dev/null");
        let mut command = Command::new("sh");
        command
            .args(["-c", &script, NDSUDO, "tegrastats"])
            .args(arguments);
        command.stdin(Stdio::piped()).output().expect("sh runs")
    }

    #[test]
    fn needs_the_two_pipes_for_itself() {
        let refused = [
            ndsudo(&["tegrastats"]),
            supervised("5<&3", &[]),
            supervised("5>&4", &[]),
            supervised("4>/dev/null", &[]),
            supervised("3</dev/null", &[]),
        ];
        for output in refused {
            assert_eq!(output.status.code(), Some(126));
            assert!(output.stdout.is_empty());
            assert!(
                String::from_utf8_lossy(&output.stderr).contains("private control/status pipes")
            );
        }
    }

    #[test]
    fn says_why_it_does_not_start() {
        let output = supervised("", &["--interval", "10"]);
        assert_eq!(output.stdout, b"NDSUP1 refused arguments\n");
        assert_eq!(output.status.code(), Some(126));
        if !runs_as_root() {
            let output = supervised("", &[]);
            assert_eq!(output.stdout, b"NDSUP1 refused privilege\n");
            assert_eq!(output.status.code(), Some(126));
        }
    }
}
