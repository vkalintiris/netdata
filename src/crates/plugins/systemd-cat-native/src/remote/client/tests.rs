// SPDX-License-Identifier: GPL-3.0-or-later

use std::io::{BufRead as _, BufReader, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::time::Instant;

use super::*;
use crate::cli::{Credential, Trust};

const SHORT: Duration = Duration::from_millis(500);

/// A server on this host that gives each connection to `serve`, with its number.
fn server(serve: impl Fn(usize, TcpStream) + Send + 'static) -> String {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let address = listener.local_addr().unwrap().to_string();
    std::thread::spawn(move || {
        for (number, stream) in listener.incoming().flatten().enumerate() {
            serve(number, stream);
        }
    });
    address
}

fn client(url: String, silence: Duration) -> Client {
    let none = || Credential {
        path: "/nonexistent".into(),
        required: false,
    };
    let remote = Remote {
        url,
        key: none(),
        cert: none(),
        trust: Trust::All,
        namespace: None,
        keep_trying: false,
    };
    Client::with_silence(&remote, silence).unwrap()
}

/// The length of the body of the next request, whose head is read. `None` at the end.
fn head(reader: &mut BufReader<impl Read>) -> Option<usize> {
    let mut head = String::new();
    while !head.ends_with("\r\n\r\n") {
        if reader.read_line(&mut head).unwrap_or(0) == 0 {
            return None;
        }
    }
    let head = head.to_ascii_lowercase();
    let length = head.lines().find_map(|l| l.strip_prefix("content-length:"));
    length?.trim().parse().ok()
}

fn answer(reader: &mut BufReader<TcpStream>) {
    let answer = b"HTTP/1.1 200 OK\r\nContent-Length: 0\r\n\r\n";
    reader.get_mut().write_all(answer).unwrap();
}

fn body() -> Vec<u8> {
    vec![b'x'; 16 << 20]
}

#[test]
fn a_server_that_stops_reading_ends_the_upload() {
    let (keep, kept) = std::sync::mpsc::channel();
    let url = server(move |_, stream| keep.send(stream).unwrap());
    let client = client(url, SHORT);
    let start = Instant::now();
    let failure = client.upload(&body()).unwrap_err();
    assert!(failure.contains("does not respond"), "{failure}");
    assert!(start.elapsed() < Duration::from_secs(20));
    drop(kept);
}

#[test]
fn a_slow_server_that_goes_on_gets_everything() {
    // longer than the server needs for what the system still holds when all is written
    let silence = Duration::from_secs(2);
    let url = server(|_, stream| {
        let mut reader = BufReader::new(stream);
        let mut left = head(&mut reader).unwrap();
        let mut part = vec![0; 1 << 20];
        while left > 0 {
            std::thread::sleep(Duration::from_millis(100));
            let size = left.min(part.len());
            reader.read_exact(&mut part[..size]).unwrap();
            left -= size;
        }
        answer(&mut reader);
    });
    let client = client(url, silence);
    let start = Instant::now();
    client.upload(&vec![b'x'; 32 << 20]).unwrap();
    assert!(start.elapsed() > silence, "the server was not slow");
}

#[test]
fn a_kept_connection_that_closes_is_replaced_once() {
    let (sender, requests) = std::sync::mpsc::channel();
    let url = server(move |number, stream| {
        let mut reader = BufReader::new(stream);
        let mut served = 0;
        while let Some(length) = head(&mut reader) {
            std::io::copy(
                &mut reader.by_ref().take(length as u64),
                &mut std::io::sink(),
            )
            .unwrap();
            sender.send(number).unwrap();
            // the first connection closes on its second request, and the third at once
            if number == 2 || (number == 0 && served == 1) {
                return;
            }
            answer(&mut reader);
            served += 1;
            if number == 1 {
                return;
            }
        }
    });
    // not about silence: the server answers, however busy the machine is
    let client = client(url, nd_test::LIMIT);
    client.upload(b"A=1\n\n").unwrap();
    client.upload(b"A=2\n\n").unwrap();
    assert_eq!(requests.try_iter().collect::<Vec<_>>(), [0, 0, 1]);
    // a new connection that fails is not tried again
    client.upload(b"A=3\n\n").unwrap_err();
    assert_eq!(requests.try_iter().collect::<Vec<_>>(), [2]);
}
