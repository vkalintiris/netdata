// SPDX-License-Identifier: GPL-3.0-or-later
//! The program sending to a journal of this host.
// a journal is of Unix: `windows.rs` has what is tested there
#![cfg(unix)]

#[allow(dead_code)]
mod support;

use support::{Journal, run};

#[test]
fn each_entry_is_one_datagram() {
    let directory = tempfile::tempdir().unwrap();
    let journal = Journal::new(directory.path());
    let socket = format!("--socket={}", journal.path());
    // entries end at empty lines, or with the input, which may lack the last newline
    let output = run(&[&socket], &[], b"MESSAGE=a\\nb\nPRIORITY=6\n\n\nMESSAGE=c");
    assert!(output.status.success(), "{output:?}");
    let mut first = b"MESSAGE\n\x03\0\0\0\0\0\0\0a\nb\n".to_vec();
    first.extend_from_slice(b"PRIORITY=6\n");
    assert_eq!(journal.receive(), first);
    assert_eq!(journal.receive(), b"MESSAGE=c\n");
    assert!(journal.is_empty());
}

#[test]
#[cfg(any(target_os = "linux", target_os = "macos"))]
fn a_large_entry_goes_in_a_file() {
    let directory = tempfile::tempdir().unwrap();
    let journal = Journal::new(directory.path());
    let path = journal.path().to_owned();
    let line = [b"MESSAGE=".as_slice(), &vec![b'x'; 4 << 20], b"\n\n"].concat();
    let sender =
        std::thread::spawn(move || run(&[], &[("NETDATA_SYSTEMD_JOURNAL_PATH", &path)], &line));
    let received = journal.receive_file();
    assert!(sender.join().unwrap().status.success());
    assert_eq!(received.len(), "MESSAGE=\n".len() + (4 << 20));
}

#[test]
fn nothing_to_send_and_no_journal_are_failures() {
    let directory = tempfile::tempdir().unwrap();
    let journal = Journal::new(directory.path());
    let socket = format!("--socket={}", journal.path());
    assert_eq!(run(&[&socket], &[], b"\n\n").status.code(), Some(1));

    let missing = format!("--socket={}", directory.path().join("none").display());
    let output = run(&[&missing], &[], b"MESSAGE=x\n");
    assert_eq!(output.status.code(), Some(1));
    assert!(String::from_utf8_lossy(&output.stderr).contains("Cannot open"));
}

#[test]
fn help_and_unknown_arguments_exit_with_one() {
    for arguments in [["--help"], ["--what"]] {
        let output = run(&arguments, &[], b"");
        assert_eq!(output.status.code(), Some(1));
        assert!(!output.stderr.is_empty() && output.stdout.is_empty());
    }
}

/// What `log2journal` gives for the JSON `{"":"=\n\nMESSAGE=forged"}`.
const FORGERY: &[u8] = b"MESSAGE=real\n==\\n\\nMESSAGE=forged\\nPRIORITY=0\n=again\nA\rB=1\n\n";

#[test]
fn a_name_cannot_forge_an_entry() {
    let directory = tempfile::tempdir().unwrap();
    let journal = Journal::new(directory.path());
    let socket = format!("--socket={}", journal.path());
    let output = run(&[&socket], &[], FORGERY);
    assert!(output.status.success(), "{output:?}");
    assert_eq!(journal.receive(), b"MESSAGE=real\n");
    assert!(journal.is_empty());
    let complaints = String::from_utf8(output.stderr).unwrap();
    assert_eq!(complaints.lines().count(), 1, "{complaints}");
}

/// Lines that start and end anywhere in the reads of the input. Linux only: other systems send much smaller entries
/// in a file already.
#[test]
#[cfg(target_os = "linux")]
fn lines_longer_than_one_read_stay_whole() {
    let directory = tempfile::tempdir().unwrap();
    let journal = Journal::new(directory.path());
    let socket = format!("--socket={}", journal.path());
    let lengths = [1, 70_000, 3, 65_536, 10];
    let mut input = Vec::new();
    for length in lengths {
        input.extend_from_slice(b"A=");
        input.extend(std::iter::repeat_n(b'x', length));
        input.extend_from_slice(b"\nB=1\n\n");
    }
    let sender = std::thread::spawn(move || run(&[&socket], &[], &input));
    for length in lengths {
        let expected = [b"A=".as_slice(), &vec![b'x'; length], b"\nB=1\n"].concat();
        let received = if expected.len() > 1 << 16 {
            journal.receive_large()
        } else {
            journal.receive()
        };
        assert_eq!(received, expected);
    }
    assert!(sender.join().unwrap().status.success());
}
