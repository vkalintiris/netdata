// SPDX-License-Identifier: GPL-3.0-or-later

//! The answers in `testdata` are recorded from CUPS 2.4.

use std::io::{BufRead, BufReader, Write};
use std::net::TcpListener;
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::Path;

use super::*;
use crate::server::Encryption;

const PRINTERS: &[u8] = include_bytes!("testdata/printers.ipp");
const JOBS: &[u8] = include_bytes!("testdata/jobs.ipp");
const NO_PRINTERS: &[u8] = include_bytes!("testdata/no-printers.ipp");

#[test]
fn reads_the_queues_of_a_server() {
    let found = ipp::Response::parse(PRINTERS).map(|r| printers(&r));
    let found = found.unwrap_or_default();
    let names: Vec<_> = found.iter().map(|p| p.name.as_str()).collect();
    assert_eq!(
        names,
        [
            "busy",
            "closed",
            "drücker",
            "group1",
            "holder",
            "idle-one",
            "stopped-one"
        ]
    );
    assert_eq!(found.iter().filter(|p| p.accepting_jobs).count(), 6);
    assert_eq!(found.iter().filter(|p| p.shared).count(), 6);
    assert_eq!(found.iter().filter(|p| p.state == Some(5)).count(), 2);
}

#[test]
fn reads_the_active_jobs_and_names_their_queues_like_the_printers() {
    let found = ipp::Response::parse(JOBS).map(|r| jobs(&r));
    let found: Vec<_> = found
        .unwrap_or_default()
        .into_iter()
        .map(|j| (j.destination, j.state, j.kilobytes))
        .collect();
    let job = |name: &str, state, kilobytes| (name.to_string(), state, kilobytes);
    assert_eq!(
        found,
        [
            job("busy", 3, 3),
            job("holder", 3, 9),
            job("holder", 3, 3),
            job("holder", 4, 9),
            job("drücker", 4, 3),
        ]
    );
}

#[test]
fn percent_signs_that_escape_nothing_stay() {
    assert_eq!(percent_decode("a%2Fb%"), "a/b%");
    assert_eq!(percent_decode("%zz%4"), "%zz%4");
}

/// A system whose user is `netdata` and that has no files.
struct Nothing;

impl System for Nothing {
    fn variable(&self, _: &str) -> Option<String> {
        None
    }
    fn read(&self, _: &Path) -> Option<String> {
        None
    }
    fn is_readable(&self, _: &Path) -> bool {
        false
    }
    fn home_of_user(&self) -> Option<std::path::PathBuf> {
        None
    }
    fn login_name(&self, _: Option<&str>) -> Option<String> {
        Some("netdata".to_string())
    }
}

/// A system on which the certificate of the administrators can be read.
struct Certificates;

impl System for Certificates {
    fn variable(&self, _: &str) -> Option<String> {
        None
    }
    fn read(&self, _: &Path) -> Option<String> {
        Some("secret\n".to_string())
    }
    fn is_readable(&self, _: &Path) -> bool {
        false
    }
    fn home_of_user(&self) -> Option<std::path::PathBuf> {
        None
    }
    fn login_name(&self, _: Option<&str>) -> Option<String> {
        Some("netdata".to_string())
    }
}

/// Reads one request and returns its headers.
fn take_request(stream: &mut impl BufRead) -> String {
    let mut head = String::new();
    let mut length = 0;
    loop {
        let mut line = String::new();
        if stream.read_line(&mut line).unwrap_or(0) == 0 || line == "\r\n" {
            break;
        }
        if let Some(value) = line.strip_prefix("Content-Length: ") {
            length = value.trim().parse().unwrap_or(0);
        }
        head.push_str(&line);
    }
    let mut body = vec![0; length];
    stream.read_exact(&mut body).ok();
    head
}

fn reply(stream: &mut BufReader<UnixStream>, status: &str, headers: &str, body: &[u8]) {
    let mut out = format!(
        "HTTP/1.1 {status}\r\n{headers}Content-Length: {}\r\n\r\n",
        body.len()
    )
    .into_bytes();
    out.extend(body);
    stream.get_mut().write_all(&out).ok();
}

fn client(socket: &Path) -> Client<Nothing> {
    let server = Server {
        address: Address::Socket(socket.to_path_buf()),
        version: (2, 0),
        encryption: Encryption::IfRequested,
        user: "netdata".to_string(),
        state_dir: "/nonexistent".into(),
    };
    Client::new(server, Nothing)
}

#[test]
fn answers_a_challenge_and_replaces_a_connection_that_the_server_closed() {
    let dir = tempfile::tempdir().expect("temporary directory");
    let path = dir.path().join("cups.sock");
    let listener = UnixListener::bind(&path).expect("socket");
    let server = std::thread::spawn(move || {
        let accept = || BufReader::new(listener.accept().expect("connection").0);
        let mut first = accept();
        let unauthorized = take_request(&mut first);
        let challenge = "WWW-Authenticate: Basic realm=\"CUPS\", PeerCred\r\n";
        reply(&mut first, "401 Unauthorized", challenge, b"");

        let mut second = accept();
        let authorized = take_request(&mut second);
        reply(&mut second, "200 OK", "", NO_PRINTERS);
        // closed without a word, as after the keep-alive time of the server
        drop(second);

        let mut third = accept();
        let again = take_request(&mut third);
        reply(&mut third, "200 OK", "", JOBS);
        [unauthorized, authorized, again]
    });

    let mut client = client(&path);
    assert_eq!(client.printers().ok(), Some(Vec::new()));
    assert_eq!(client.jobs().map(|j| j.len()).ok(), Some(5));
    let requests = server.join().expect("server");
    let with_credentials: Vec<bool> = requests
        .iter()
        .map(|r| r.contains("Authorization: PeerCred netdata\r\n"))
        .collect();
    assert_eq!(with_credentials, [false, true, true]);
    assert!(requests.iter().all(|r| r.contains("Host: localhost\r\n")));
}

#[test]
fn a_password_is_not_asked_for() {
    let dir = tempfile::tempdir().expect("temporary directory");
    let path = dir.path().join("cups.sock");
    let listener = UnixListener::bind(&path).expect("socket");
    let server = std::thread::spawn(move || {
        let mut stream = BufReader::new(listener.accept().expect("connection").0);
        take_request(&mut stream);
        let challenge = "WWW-Authenticate: Basic realm=\"CUPS\"\r\n";
        reply(&mut stream, "401 Unauthorized", challenge, b"");
    });

    assert!(matches!(client(&path).jobs(), Err(Error::Http(401))));
    server.join().expect("server");
}

#[test]
fn a_queue_without_a_name_is_passed_over() {
    let mut message = b"\x02\x00\x00\x00\x00\x00\x00\x01\x04".to_vec();
    message.extend(b"\x42\x00\x0cprinter-name\x00\x00");
    message.extend(b"\x45\x00\x15printer-uri-supported\x00\x01u\x03");
    let found = ipp::Response::parse(&message).map(|r| printers(&r));
    assert_eq!(found, Ok(Vec::new()));
}

#[test]
fn a_server_that_never_finishes_its_answer_is_given_up() {
    let dir = tempfile::tempdir().expect("temporary directory");
    let path = dir.path().join("cups.sock");
    let listener = UnixListener::bind(&path).expect("socket");
    let server = std::thread::spawn(move || {
        let mut stream = BufReader::new(listener.accept().expect("connection").0);
        take_request(&mut stream);
        // until the client hangs up
        while stream
            .get_mut()
            .write_all(b"HTTP/1.1 100 Continue\r\n\r\n")
            .is_ok()
        {}
    });

    let mut client = client(&path);
    client.timeout = Duration::from_millis(300);
    let started = Instant::now();
    assert!(matches!(client.jobs(), Err(Error::Io(_))));
    assert!(started.elapsed() < Duration::from_secs(20));
    server.join().expect("server");
}

/// Answers each request of one TCP connection with the next reply, and returns their headers.
fn serve_tcp(listener: TcpListener, replies: &[&str]) -> Vec<String> {
    let mut stream = BufReader::new(listener.accept().expect("connection").0);
    let mut requests = Vec::new();
    for reply in replies {
        requests.push(take_request(&mut stream));
        stream.get_mut().write_all(reply.as_bytes()).ok();
    }
    requests
}

fn tcp_client(listener: &TcpListener, encryption: Encryption) -> Client<Certificates> {
    let server = Server {
        address: Address::Host {
            name: "127.0.0.1".to_string(),
            port: listener.local_addr().expect("address").port(),
        },
        version: (2, 0),
        encryption,
        user: "netdata".to_string(),
        state_dir: "/run/cups".into(),
    };
    Client::new(server, Certificates)
}

#[test]
fn no_token_over_tcp_also_on_loopback() {
    let listener = TcpListener::bind("127.0.0.1:0").expect("socket");
    let mut client = tcp_client(&listener, Encryption::IfRequested);
    let server = std::thread::spawn(move || {
        let challenge = "HTTP/1.1 401 Unauthorized\r\nWWW-Authenticate: Local trc=\"y\"\r\n\
                         Content-Length: 0\r\n\r\n";
        serve_tcp(listener, &[challenge])
    });

    assert!(matches!(client.jobs(), Err(Error::Http(401))));
    let requests = server.join().expect("server");
    assert!(!requests.iter().any(|r| r.contains("Authorization")));
}

#[test]
fn a_demand_for_encryption_is_followed_also_when_never_is_set() {
    let listener = TcpListener::bind("127.0.0.1:0").expect("socket");
    let mut client = tcp_client(&listener, Encryption::Never);
    let server = std::thread::spawn(move || {
        let demand = "HTTP/1.1 426 Upgrade Required\r\nContent-Length: 0\r\n\r\n";
        serve_tcp(listener.try_clone().expect("listener"), &[demand]);
        // no switch: enough to see what was asked for
        serve_tcp(listener, &["HTTP/1.1 200 OK\r\nContent-Length: 0\r\n\r\n"])
    });

    assert!(client.jobs().is_err());
    let asked = server.join().expect("server");
    assert!(
        asked.iter().all(|r| r.starts_with("OPTIONS * HTTP/1.1")),
        "{asked:?}"
    );
}
