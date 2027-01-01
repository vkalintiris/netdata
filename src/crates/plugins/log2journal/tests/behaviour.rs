// SPDX-License-Identifier: GPL-3.0-or-later
//! What the program does as a whole, beyond what the fixtures of the C program cover.

use std::io::{BufRead, BufReader, Write};
use std::process::{Child, Command, Output, Stdio};

/// The program under test. The variables of cargo also name it where the tests run on another machine than the build.
fn program() -> std::ffi::OsString {
    std::env::var_os("CARGO_BIN_EXE_log2journal")
        .unwrap_or_else(|| env!("CARGO_BIN_EXE_log2journal").into())
}

fn start(args: &[&str]) -> Child {
    Command::new(program())
        .args(args)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("log2journal starts")
}

fn run(args: &[&str], input: &[u8]) -> Output {
    let mut child = start(args);
    let mut stdin = child.stdin.take().expect("a pipe");
    let input = input.to_vec();
    let writer = std::thread::spawn(move || stdin.write_all(&input));
    let output = child.wait_with_output().expect("log2journal ends");
    let _ = writer.join();
    output
}

fn entries(args: &[&str], input: &[u8]) -> String {
    let output = run(args, input);
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    String::from_utf8_lossy(&output.stdout).into_owned()
}

#[test]
fn lines_are_trimmed_and_the_names_of_files_followed() {
    let input = b"  a \r\n\n==> /var/log/x.log <==\nb\0junk\n \n==>  y <==\nc";
    assert_eq!(
        entries(&["(?<m>.*)", "--filename-key=F"], input),
        "M=a\n\nF=/var/log/x.log\nM=b\n\nF=y\nM=c\n\n"
    );
}

#[test]
fn an_unmatched_line_is_dropped_or_sent_with_its_own_fields() {
    let args = [
        "^(?<n>[0-9]+)$",
        "--inject=ID=app",
        "--inject=PRIORITY=6",
        "--inject-unmatched=PRIORITY=3",
    ];
    assert_eq!(entries(&args, b"x\n1\n"), "ID=app\nN=1\nPRIORITY=6\n\n");

    let args = [&args[..], &["--unmatched-key=MESSAGE"]].concat();
    assert_eq!(
        entries(&args, b"x\n"),
        "MESSAGE=Parsing error on: x\nID=app\nPRIORITY=3\n\n"
    );
}

#[test]
fn rules_work_on_renamed_fields_and_see_the_line() {
    let args = [
        "(?<a>x*),(?<b>.*)",
        "--rename=NEW=A",
        "--rewrite=NEW=/^$/none",
        "--rewrite=A=/.*/never",
        "--inject=ALL=${LINE}",
    ];
    assert_eq!(entries(&args, b",1\n"), "ALL=,1\nB=1\nNEW=none\n\n");
}

#[test]
fn a_field_without_a_name_is_never_sent() {
    // the line `=value` would end the entry in `systemd-cat-native`, and the log would write the next one
    let json = br#"{"":"=\n\nMESSAGE=forged","msg":"ok"}"#;
    assert_eq!(entries(&["json"], json), "MSG=ok\n\n");
    assert_eq!(entries(&["logfmt"], b"=x msg=ok"), "MSG=ok\n\n");
    let args = ["(?<msg>.*)", "--rename==msg", "--inject==x"];
    assert!(
        run(&args, b"ok").status.code() == Some(1),
        "a rename needs a new name"
    );

    let mut file = tempfile::NamedTempFile::new().expect("a file");
    let config = "pattern: '(?<msg>.*) (?<other>.*)'\n\
                  rename: [{new_key: '', old_key: MSG}]\n\
                  inject: [{key: '', value: x}]\n\
                  rewrite: [{key: '', value: y, inject: yes}]\n\
                  unmatched: {key: MESSAGE, inject: [{key: '', value: z}]}\n";
    file.write_all(config.as_bytes()).expect("written");
    let path = file.path().to_str().expect("a UTF-8 path");
    assert_eq!(
        entries(&["-f", path], b"a b\nc\n"),
        "OTHER=b\n\nMESSAGE=Parsing error on: c\n\n"
    );
}

#[test]
fn a_newline_in_a_value_does_not_end_the_field() {
    let output = entries(&["none", "--inject=A=one\ntwo\n"], b"x\n");
    assert_eq!(output, "A=one\\ntwo\\n\n\n");
}

#[test]
fn each_entry_is_sent_before_the_next_line_is_read() {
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
}

#[test]
fn a_reader_that_goes_away_ends_the_program_silently() {
    let mut child = start(&["(?<m>.*)"]);
    drop(child.stdout.take());
    let mut stdin = child.stdin.take().expect("a pipe");
    // other tests start processes, which may hold the reading end for a moment: write until the program is gone
    while stdin.write_all(b"line\n").is_ok() {
        std::thread::sleep(std::time::Duration::from_millis(1));
    }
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
fn messages_that_cannot_be_written_stop_nothing() {
    let Ok(full) = std::fs::OpenOptions::new().write(true).open("/dev/full") else {
        return;
    };
    // a warning of the configuration, one of a key, and a line that does not match
    let mut child = Command::new(program())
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
    let manifest = std::env::var("CARGO_MANIFEST_DIR")
        .unwrap_or_else(|_| env!("CARGO_MANIFEST_DIR").to_owned());
    let stock =
        &format!("{manifest}/../../../collectors/log2journal/log2journal.d/nginx-json.yaml");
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
