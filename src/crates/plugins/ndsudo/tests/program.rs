// SPDX-License-Identifier: GPL-3.0-or-later
//! Runs the program as it is built, without setuid: what it refuses, and with which exit code. What it does as root is
//! tried in a virtual machine.

use std::process::{Command, Output, Stdio};

const NDSUDO: &str = env!("CARGO_BIN_EXE_ndsudo");

/// A name that `smartctl` may get, whether the disk is there or not.
const DISK: &str = if cfg!(target_os = "macos") {
    "/dev/disk0"
} else {
    "/dev/nvme0"
};

fn ndsudo(arguments: &[&str]) -> Output {
    let mut command = Command::new(NDSUDO);
    command.args(arguments).stdin(Stdio::null());
    command.output().expect("ndsudo runs")
}

/// Whether what is refused to a user without root can be seen here.
fn is_without_root() -> bool {
    nd_test::has("user other than root", !nix::unistd::geteuid().is_root())
}

#[test]
fn each_refusal_has_its_exit_code() {
    let cases: [(&[&str], i32, &str); 13] = [
        (&[], 1, "a command is required"),
        (&["--test"], 1, "after --test"),
        (&["nvme-list", "a;b"], 2, "invalid characters"),
        (
            &["--test", "fail2ban-client-status-jail", "--jail", "a@b"],
            2,
            "invalid characters",
        ),
        (&["nvme-list", "stray"], 2, "takes no arguments"),
        (
            &["--test", "varnishstat-stats", "--instanceName", "../x"],
            2,
            "without '/'",
        ),
        (
            &["--test", "nvme-smart-log", "--device", "/dev/null"],
            2,
            "not a device that this command may read",
        ),
        (
            &["--test", "igt-json", "--interval", "1"],
            2,
            "not a number in the range",
        ),
        (
            &[
                "--test",
                "smartctl-json-device-info",
                "--deviceName",
                DISK,
                "--deviceType",
                "no-such-type",
                "--powerMode",
                "never",
            ],
            2,
            "not one of the types",
        ),
        (&["no-such-command"], 3, "not recognized"),
        (&["--test", "--help"], 3, "not recognized"),
        (
            &["--test", "nvme-smart-log", "--device", "-h"],
            5,
            "must not start with '-'",
        ),
        (
            &["--test", "nvme-smart-log"],
            5,
            "variable '--device' is required",
        ),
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

/// The documentation of the Go collectors (`metadata.yaml`) quotes these messages, and the tests of the installer the
/// one about Java. `NotInstalled` depends on the host, and is checked with its type.
#[test]
fn messages_that_the_documentation_quotes() {
    let cases: [(&[&str], &str); 4] = [
        (
            &["ethtool-module-info", "--devname", "a@b"],
            "invalid characters in parameters: command line argument No 3 includes invalid character '@'\n",
        ),
        (
            &["varnishstat-stats", "--instanceName", ".."],
            "invalid command parameters: varnishstat-stats: --instanceName must not be '.' or '..'\n",
        ),
        (
            &["nvme-list", "extra"],
            "invalid command parameters: nvme-list takes no arguments\n",
        ),
        (
            &["ethtool-module-info", "--devname", "a\u{1b}"],
            "invalid characters in parameters: command line argument No 3 includes invalid character '\\x1b'\n",
        ),
    ];
    for (arguments, message) in cases {
        assert_eq!(String::from_utf8_lossy(&ndsudo(arguments).stderr), message);
    }
}

#[test]
fn without_root_nothing_runs() {
    if !is_without_root() {
        return;
    }
    let output = ndsudo(&["nvme-list"]);
    assert_eq!(output.status.code(), Some(7));
    assert!(output.stdout.is_empty());
    // the documentation quotes this one too
    let message = "ndsudo: failed to acquire root privileges (is the binary setuid-root?): ";
    assert!(String::from_utf8_lossy(&output.stderr).starts_with(message));
}

#[test]
fn help_shows_the_table() {
    let output = ndsudo(&["--help"]);
    let text = String::from_utf8(output.stdout).expect("text");
    assert_eq!(output.status.code(), Some(0));
    assert!(text.contains("- Command    : nvme-smart-log\n  Executables: nvme\n"));
    assert!(text.contains("  Parameters : smart-log {{device}} --output-format=json\n"));
    assert!(text.contains("  May start with '-': {{devname}}\n"));
    assert!(text.contains("milliseconds from\n900 to 2500.\n"));
    assert!(text.contains("For varnishstat-stats, --instanceName"));
    #[cfg(target_os = "macos")]
    assert!(text.contains("A copy of Homebrew's program that is given to root is no way out"));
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
        if is_without_root() {
            let output = supervised("", &[]);
            assert_eq!(output.stdout, b"NDSUP1 refused privilege\n");
            assert_eq!(output.status.code(), Some(126));
        }
    }
}

/// The plugin of the C daemon asks for these, and that daemon can run with the Rust plugins.
#[cfg(target_os = "macos")]
#[test]
fn the_c_daemon_can_read_thermal_pressure() {
    for (name, variable, line) in [
        (
            "powermetrics-thermal-smc-gpu",
            "--sampleWindowMs",
            "-n 1 -i 1000 -s thermal,smc,gpu_power -f plist",
        ),
        (
            "powermetrics-thermal-loop",
            "--sampleIntervalMs",
            "-b 0 -i 1000 -s thermal -f plist",
        ),
    ] {
        let output = ndsudo(&["--test", name, variable, "1000"]);
        let said = String::from_utf8_lossy(&output.stderr).replace('\'', "");
        assert_eq!(output.status.code(), Some(0), "{name}: {output:?}");
        assert!(said.contains(line), "{name}: {said}");
    }
}
