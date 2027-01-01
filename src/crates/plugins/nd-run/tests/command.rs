// SPDX-License-Identifier: GPL-3.0-or-later
//! What a command gets from `nd-run`, seen as a user that cannot switch to another one.

use std::os::unix::process::ExitStatusExt;

use common::{nd_run, output_of};

mod common;

/// Has SIGPIPE ignored, as Netdata does, and then runs the program that follows.
const IGNORE_SIGPIPE: &str = "trap '' PIPE; exec \"$@\"";

#[test]
fn the_environment_is_minimal_unless_preserved() {
    let caller = [
        ("PATH", "/usr/bin:/bin"),
        ("SECRET", "a=b\nc"),
        ("HOME", "/caller"),
        ("LD_PRELOAD", ""),
        ("DYLD_PRINT_LIBRARIES", "1"),
        ("__CF_USER_TEXT_ENCODING", "0x0:0:0"),
    ];
    let names_with = |arguments: &[&str]| {
        let output = output_of(nd_run(arguments).envs(caller));
        assert!(output.status.success());
        String::from_utf8(output.stdout).expect("text")
    };
    let minimal = names_with(&["env", "-0"]);
    let mut names: Vec<_> = minimal
        .split_terminator('\0')
        .filter_map(|entry| entry.split('=').next())
        .collect();
    names.sort_unstable();
    assert_eq!(
        names,
        [
            "HOME", "LC_ALL", "LOGNAME", "PATH", "SHELL", "TMPDIR", "USER"
        ]
    );
    assert!(!minimal.contains("/caller"));

    let preserved = names_with(&["--preserve-env", "--", "env", "-0"]);
    assert!(preserved.split('\0').any(|entry| entry == "SECRET=a=b\nc"));
    assert!(!preserved.contains("/caller"));
}

#[test]
fn arguments_arrive_as_they_are() {
    let words = ["", "a b", "$(false);*", "--preserve-env", "--"];
    let mut command = nd_run(&["/usr/bin/printf", "%s|"]);
    let output = output_of(command.args(words));
    assert_eq!(output.stdout, b"|a b|$(false);*|--preserve-env|--|");
}

#[test]
fn exit_codes_are_those_of_the_command_or_of_its_start() {
    let code = |arguments: &[&str]| output_of(&mut nd_run(arguments)).status.code();
    assert_eq!(code(&["/bin/sh", "-c", "exit 42"]), Some(42));
    assert_eq!(code(&["/no/such/program"]), Some(127));
    assert_eq!(code(&[""]), Some(127));
    assert_eq!(code(&["/etc/passwd"]), Some(126));
    assert_eq!(code(&[]), Some(1));
    assert_eq!(code(&["--preserve-env", "true"]), Some(1));
}

#[test]
fn the_command_can_die_of_sigpipe() {
    let mut command = std::process::Command::new("sh");
    command.args([
        "-c",
        IGNORE_SIGPIPE,
        "sh",
        common::ND_RUN,
        "/bin/sh",
        "-c",
        "kill -PIPE $$; echo alive",
    ]);
    let output = output_of(&mut command);
    assert_eq!(output.status.signal(), Some(libc::SIGPIPE));
    assert!(output.stdout.is_empty());
}

#[test]
#[cfg(target_os = "linux")]
fn the_command_has_one_identity_and_no_capabilities() {
    let output = output_of(&mut nd_run(&["/bin/cat", "/proc/self/status"]));
    let status = String::from_utf8(output.stdout).expect("text");
    let field = |name: &str| {
        let line = status
            .lines()
            .find_map(|line| line.strip_prefix(name))
            .expect("the field");
        line.split_whitespace().collect::<Vec<_>>()
    };
    for name in ["CapInh:", "CapPrm:", "CapEff:", "CapAmb:"] {
        assert_eq!(field(name), ["0000000000000000"], "{name}");
    }
    for name in ["Uid:", "Gid:"] {
        let ids = field(name);
        assert!(ids.iter().all(|id| id == &ids[0]), "{name} {ids:?}");
    }
    // As documented: only a supervised command is kept from setuid programs.
    assert_eq!(field("NoNewPrivs:"), ["0"]);
}

#[test]
#[cfg(any(target_os = "linux", target_os = "macos"))]
fn files_that_the_caller_left_open_are_closed() {
    let mut command = std::process::Command::new("sh");
    let directory = if cfg!(target_os = "linux") {
        "/proc/self/fd"
    } else {
        "/dev/fd"
    };
    let script = format!("exec \"$0\" ls {directory} 3</etc/passwd 9</etc/passwd");
    let output = output_of(command.args(["-c", &script, common::ND_RUN]));
    // The last one is that of `ls`, for the listing.
    assert_eq!(output.stdout, b"0\n1\n2\n3\n");
}
