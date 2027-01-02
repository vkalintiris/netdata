// SPDX-License-Identifier: GPL-3.0-or-later
//! What a client of the server does.

use std::io::{Read, Write};
use std::net::{SocketAddr, TcpStream};

pub(crate) fn connect(address: SocketAddr) -> TcpStream {
    let stream = TcpStream::connect(address).unwrap();
    stream.set_read_timeout(Some(nd_test::LIMIT)).unwrap();
    stream
}

/// Sends a request and reads until the server closes.
pub(crate) fn exchange(address: SocketAddr, request: &[u8]) -> Vec<u8> {
    let mut stream = connect(address);
    stream.write_all(request).unwrap();
    let mut reply = Vec::new();
    stream.read_to_end(&mut reply).unwrap();
    reply
}

pub(crate) fn split(reply: &[u8]) -> (String, &[u8]) {
    let end = reply
        .windows(4)
        .position(|w| w == b"\r\n\r\n")
        .expect("no header end")
        + 4;
    (
        String::from_utf8_lossy(&reply[..end]).into_owned(),
        &reply[end..],
    )
}

pub(crate) fn get(address: SocketAddr, target: &str) -> (String, String) {
    let reply = exchange(address, format!("GET {target} HTTP/1.1\r\n\r\n").as_bytes());
    let (header, body) = split(&reply);
    (header, String::from_utf8_lossy(body).into_owned())
}

pub(crate) fn status(header: &str) -> u16 {
    header[9..12].parse().unwrap()
}

/// Reads one response of a kept connection.
pub(crate) fn read_response(stream: &mut impl Read) -> (String, Vec<u8>) {
    let mut reply = Vec::new();
    let mut byte = [0];
    while !reply.ends_with(b"\r\n\r\n") {
        stream.read_exact(&mut byte).unwrap();
        reply.push(byte[0]);
    }
    let header = String::from_utf8(reply).unwrap();
    let length = header
        .split("Content-Length: ")
        .nth(1)
        .map_or(0, |v| v.split("\r\n").next().unwrap().parse().unwrap());
    let mut body = vec![0; length];
    stream.read_exact(&mut body).unwrap();
    (header, body)
}

/// The chunks of a body, put together; each is at most 16 KiB.
pub(crate) fn unchunk(mut body: &[u8]) -> Vec<u8> {
    let mut whole = Vec::new();
    loop {
        let line = body.windows(2).position(|w| w == b"\r\n").unwrap();
        let hex = std::str::from_utf8(&body[..line]).unwrap();
        let size = usize::from_str_radix(hex, 16).unwrap();
        body = &body[line + 2..];
        if size == 0 {
            break;
        }
        assert!(size <= 16 * 1024);
        whole.extend_from_slice(&body[..size]);
        body = &body[size + 2..];
    }
    assert_eq!(body, b"\r\n");
    whole
}
