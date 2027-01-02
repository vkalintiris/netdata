// SPDX-License-Identifier: GPL-3.0-or-later
//! The program as a process: its pipes, its exit status and the configuration that it shows.

use std::io::{BufRead, BufReader, Write};

use crate::{run, source, start};

#[test]
fn each_entry_is_sent_before_the_next_line_is_read() {
    nd_test::in_time("the entries", || {
        let mut child = start(&["(?<m>.*)"]);
        let mut stdin = child.stdin.take().expect("a pipe");
        let mut stdout = BufReader::new(child.stdout.take().expect("a pipe"));
        for line in ["one", "two"] {
            writeln!(stdin, "{line}").expect("written");
            let mut entry = String::new();
            for _ in 0..2 {
                stdout.read_line(&mut entry).expect("read");
            }
            assert_eq!(entry, format!("M={line}\n\n"));
        }
        drop(stdin);
        assert!(child.wait().expect("ends").success());
    });
}

#[test]
fn a_reader_that_goes_away_ends_the_program_silently() {
    let mut child = start(&["(?<m>.*)"]);
    drop(child.stdout.take());
    let mut stdin = child.stdin.take().expect("a pipe");
    // other tests start processes, which may hold the reading end for a moment: write until the program is gone
    nd_test::wait_until("the program to end", || stdin.write_all(b"line\n").is_err());
    drop(stdin);
    let output = child.wait_with_output().expect("ends");
    #[cfg(unix)]
    assert_eq!(
        std::os::unix::process::ExitStatusExt::signal(&output.status),
        Some(13)
    );
    #[cfg(windows)]
    assert_eq!(output.status.code(), Some(1));
    assert!(output.stderr.is_empty());
}

#[test]
#[cfg(any(target_os = "linux", target_os = "freebsd"))]
fn messages_that_cannot_be_written_stop_nothing() {
    use std::process::{Command, Stdio};

    let full = std::fs::OpenOptions::new().write(true).open("/dev/full");
    let full = full.expect("/dev/full");
    // a warning of the configuration, one of a key, and a line that does not match
    let mut child = Command::new(crate::program())
        .args(["^(?<_m>y)$", "--rewrite=A=/a/b/nonsense"])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(full)
        .spawn()
        .expect("log2journal starts");
    let mut stdin = child.stdin.take().expect("a pipe");
    stdin.write_all(b"x\ny\n").expect("written");
    drop(stdin);
    let output = child.wait_with_output().expect("ends");
    assert!(output.status.success(), "{}", output.status);
    assert_eq!(output.stdout, b"_M=y\n\n");
}

#[test]
fn failures_end_with_status_1() {
    for args in [
        &[][..],
        &["("],
        &["-f", "/nonexistent/x.yaml"],
        &["json", "extra"],
    ] {
        let output = run(args, b"");
        assert_eq!(output.status.code(), Some(1), "{args:?}");
        assert!(!output.stderr.is_empty());
    }
    let help = run(&["--help"], b"");
    assert!(help.status.success());
    assert!(String::from_utf8_lossy(&help.stdout).contains("--inject-unmatched"));
}

#[test]
fn the_shown_configuration_reads_back_as_itself() {
    let mut file = tempfile::NamedTempFile::new().expect("a file");
    let stock = source().join("log2journal.d/nginx-json.yaml");
    let stock = stock.to_str().expect("a UTF-8 path");
    let first = run(&["-f", stock, "--show-config"], b"").stderr;
    file.write_all(&first).expect("written");
    let path = file.path().to_str().expect("a UTF-8 path");
    let second = run(&["-f", path, "--show-config"], b"").stderr;
    assert_eq!(
        String::from_utf8_lossy(&second),
        String::from_utf8_lossy(&first)
    );
    assert!(first.starts_with(b"pattern: json\n\nprefix: NGINX_\n"));
}
