// SPDX-License-Identifier: GPL-3.0-or-later

//! The program as the daemon runs it: variables, arguments, what it prints and how it ends.

use std::io::{BufRead, BufReader, Read, Write};
use std::os::unix::net::{UnixListener, UnixStream};
use std::process::{Command, Stdio};

const PRINTERS: &[u8] = include_bytes!("../src/testdata/printers.ipp");
const JOBS: &[u8] = include_bytes!("../src/testdata/jobs.ipp");

fn program(server: &str) -> Command {
    let mut command = Command::new(env!("CARGO_BIN_EXE_cups-plugin"));
    command
        .arg("1")
        .env_clear()
        .env("CUPS_SERVER", server)
        // no client.conf of this host
        .env("CUPS_SERVERROOT", "/nonexistent")
        .env("HOME", "/nonexistent")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null());
    command
}

fn answer(stream: &mut BufReader<UnixStream>, body: &[u8]) -> bool {
    let head = format!("HTTP/1.1 200 OK\r\nContent-Length: {}\r\n\r\n", body.len());
    reply_to(stream, &head) && stream.get_mut().write_all(body).is_ok()
}

/// Reads a request and answers it with `reply`.
fn reply_to(stream: &mut BufReader<UnixStream>, reply: &str) -> bool {
    let mut length = 0;
    loop {
        let mut line = String::new();
        if stream.read_line(&mut line).unwrap_or(0) == 0 {
            return false;
        }
        if line == "\r\n" {
            break;
        }
        if let Some(value) = line.strip_prefix("Content-Length: ") {
            length = value.trim().parse().unwrap_or(0);
        }
    }
    let mut request = vec![0; length];
    stream.read_exact(&mut request).is_ok() && stream.get_mut().write_all(reply.as_bytes()).is_ok()
}

#[test]
fn collects_then_fails_without_disabling_when_the_server_goes() {
    let dir = tempfile::tempdir().expect("temporary directory");
    let path = dir.path().join("cups.sock");
    let listener = UnixListener::bind(&path).expect("socket");
    let server = std::thread::spawn(move || {
        let mut stream = BufReader::new(listener.accept().expect("connection").0);
        assert!(answer(&mut stream, PRINTERS));
        assert!(answer(&mut stream, JOBS));
        // the listener and the connection end here, as a server that stops
    });

    let output = program(path.to_str().expect("path"))
        .spawn()
        .and_then(|child| child.wait_with_output())
        .expect("the program runs");
    server.join().expect("server");

    let text = String::from_utf8_lossy(&output.stdout);
    assert_eq!(output.status.code(), Some(1));
    assert!(!text.contains("DISABLE"), "{text}");
    for line in [
        "BEGIN \"cups.job_num_drücker\"",
        "BEGIN \"cups.dest_state\"",
        "SET \"stopped\" = 2",
    ] {
        assert!(text.contains(line), "no '{line}' in:\n{text}");
    }
}

#[test]
fn without_a_server_it_ends_with_status_one() {
    let output = program("/nonexistent/cups.sock")
        .spawn()
        .and_then(|child| child.wait_with_output())
        .expect("the program runs");
    assert_eq!(output.status.code(), Some(1));
    assert_eq!(String::from_utf8_lossy(&output.stdout), "");
}

#[test]
fn refused_jobs_leave_the_printers() {
    let dir = tempfile::tempdir().expect("temporary directory");
    let path = dir.path().join("cups.sock");
    let listener = UnixListener::bind(&path).expect("socket");
    let server = std::thread::spawn(move || {
        let mut stream = BufReader::new(listener.accept().expect("connection").0);
        assert!(answer(&mut stream, PRINTERS));
        // the jobs want a password
        let challenge = "HTTP/1.1 401 Unauthorized\r\nWWW-Authenticate: Basic\r\n\
                         Content-Length: 0\r\nConnection: close\r\n\r\n";
        assert!(reply_to(&mut stream, challenge));
        // it still accepts the connection that asks whether it is up
        drop(listener.accept());
    });

    let output = program(path.to_str().expect("path"))
        .spawn()
        .and_then(|child| child.wait_with_output())
        .expect("the program runs");
    server.join().expect("server");

    let text = String::from_utf8_lossy(&output.stdout);
    assert!(text.contains("BEGIN \"cups.dest_state\""), "{text}");
    assert!(text.contains("SET \"total\" = 7"), "{text}");
    assert!(!text.contains("cups.job_"), "{text}");
}
