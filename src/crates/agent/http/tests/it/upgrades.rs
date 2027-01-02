// SPDX-License-Identifier: GPL-3.0-or-later
//! The connections that STREAM and WebSocket take over.

use std::io::{Read, Write};

use crate::client::{connect, exchange, read_response, split, status};
use crate::site::{KEY, start, start_app, tls_client};

#[test]
fn a_stream_request_takes_over_the_connection() {
    let server = start(|_| {});
    assert_eq!(
        exchange(server.tcp, b"STREAM key=no HTTP/1.1\r\n\r\n"),
        b"denied"
    );
    {
        let mut stream = connect(server.tcp);
        stream
            .write_all(b"STREAM key=yes HTTP/1.1\r\n\r\n")
            .unwrap();
        let mut hello = [0; 5];
        stream.read_exact(&mut hello).unwrap();
        assert_eq!(&hello, b"HELLO");
        stream.write_all(b"ping").unwrap();
        let mut rest = Vec::new();
        stream.read_to_end(&mut rest).unwrap();
        assert_eq!(rest, b"ping");
    }
    let mut tls = tls_client(&server);
    tls.write_all(b"STREAM key=yes HTTP/1.1\r\n\r\n").unwrap();
    let mut hello = [0; 5];
    tls.read_exact(&mut hello).unwrap();
    assert_eq!(&hello, b"HELLO");
}

#[test]
fn a_websocket_is_opened_used_and_closed() {
    let server = start(|_| {});
    let mut stream = connect(server.tcp);
    // the key and accept value of the example in RFC 6455
    stream
        .write_all(
            b"GET /echo HTTP/1.1\r\nUpgrade: websocket\r\nConnection: Upgrade\r\n\
              Sec-WebSocket-Key: dGhlIHNhbXBsZSBub25jZQ==\r\nSec-WebSocket-Version: 13\r\n\
              Sec-WebSocket-Extensions: permessage-deflate; client_max_window_bits\r\n\r\n",
        )
        .unwrap();
    let (header, _) = read_response(&mut stream);
    assert_eq!(
        header,
        "HTTP/1.1 101 Switching Protocols\r\nServer: Netdata\r\nUpgrade: websocket\r\n\
         Connection: Upgrade\r\nSec-WebSocket-Accept: s3pPLMBiTxaQ9kYGzzhZRbK+xOo=\r\n\
         Sec-WebSocket-Extensions: permessage-deflate; client_max_window_bits=15\r\n\
         Sec-WebSocket-Version: 13\r\n\r\n"
    );
    stream.write_all(b"\x81\x82\0\0\0\0hi").unwrap();
    let mut answer = [0; 4];
    stream.read_exact(&mut answer).unwrap();
    assert_eq!(&answer, b"\x81\x02hi");
    stream.write_all(b"\x88\x82\0\0\0\0\x03\xe8").unwrap();
    let mut rest = Vec::new();
    stream.read_to_end(&mut rest).unwrap();
    assert_eq!(rest, b"\x88\x02\x03\xe8");
}

/// As the daemon in C does.
#[test]
fn a_broken_websocket_handshake_gets_its_request_back() {
    let server = start(|_| {});
    let request = b"GET /nope HTTP/1.1\r\nUpgrade: websocket\r\nConnection: Upgrade\r\n\
          Sec-WebSocket-Key: x\r\n\r\n";
    let refused = exchange(server.tcp, request);
    let (header, body) = split(&refused);
    assert_eq!(status(&header), 400);
    assert_eq!(body, request);
}

#[test]
fn shutdown_closes_websockets() {
    let server = start(|_| {});
    let mut stream = connect(server.tcp);
    stream
        .write_all(
            b"GET / HTTP/1.1\r\nUpgrade: websocket\r\nConnection: Upgrade\r\n\
              Sec-WebSocket-Key: x\r\nSec-WebSocket-Protocol: echo\r\n\r\n",
        )
        .unwrap();
    let (header, _) = read_response(&mut stream);
    assert!(header.contains("Sec-WebSocket-Protocol: echo\r\n"));
    stream.write_all(b"\x81\x81\0\0\0\0a").unwrap();
    stream.read_exact(&mut [0; 3]).unwrap();
    drop(server);
    let mut rest = Vec::new();
    stream.read_to_end(&mut rest).unwrap();
    assert_eq!(&rest[2..4], 1001u16.to_be_bytes());
}

#[test]
fn mcp_over_websocket_needs_the_whole_preview_key() {
    let server = start_app(true, |_| {});
    let handshake = |query: &str| {
        let mut stream = connect(server.tcp);
        write!(
            stream,
            "GET /mcp{query} HTTP/1.1\r\nUpgrade: websocket\r\nConnection: Upgrade\r\n\
             Sec-WebSocket-Key: x\r\n\r\n"
        )
        .unwrap();
        let (header, _) = read_response(&mut stream);
        (stream, status(&header))
    };
    assert_eq!(handshake("").1, 412);
    assert_eq!(handshake("?api_key=wrong").1, 412);
    // C takes these two as well
    for query in [format!("?api_key={KEY}zz"), format!("?xapi_key={KEY}")] {
        assert_eq!(handshake(&query).1, 412, "{query}");
    }
    for query in [format!("?api_key={KEY}&x=1"), format!("?a&api_key={KEY}")] {
        let (mut stream, code) = handshake(&query);
        assert_eq!(code, 101, "{query}");
        let expected = "God Admin 0x7ff";
        let mut frame = vec![0; 2 + expected.len()];
        stream.read_exact(&mut frame).unwrap();
        assert_eq!(&frame[2..], expected.as_bytes());
    }
}
