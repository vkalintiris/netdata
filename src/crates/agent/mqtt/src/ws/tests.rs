// SPDX-License-Identifier: GPL-3.0-or-later
//! The cases of `ws_client-unittest.c`.

use super::*;

const LIMIT: usize = 16 * 1024 * 1024;

fn frame(first: u8, payload: &[u8]) -> Vec<u8> {
    let mut out = vec![first];
    match payload.len() {
        n @ 0..=125 => out.push(n as u8),
        n @ 126..=65535 => {
            out.push(126);
            out.extend_from_slice(&(n as u16).to_be_bytes());
        }
        n => {
            out.push(127);
            out.extend_from_slice(&(n as u64).to_be_bytes());
        }
    }
    out.extend_from_slice(payload);
    out
}

struct Run {
    mqtt: BytesMut,
    out: BytesMut,
    result: Result<(), WsError>,
}

fn run(wire: &[u8], step: usize) -> Run {
    let mut decoder = Decoder::default();
    let (mut input, mut mqtt, mut out) = (BytesMut::new(), BytesMut::new(), BytesMut::new());
    let mut result = Ok(());
    for part in wire.chunks(step) {
        input.extend_from_slice(part);
        result = decoder.decode(&mut input, &mut mqtt, LIMIT, &mut out);
        if result.is_err() {
            break;
        }
    }
    Run { mqtt, out, result }
}

/// The frames of a masked stream: opcode and payload.
fn unmask(mut wire: &[u8]) -> Vec<(u8, Vec<u8>)> {
    let mut frames = Vec::new();
    while !wire.is_empty() {
        assert_eq!(wire[0] & 0xf0, 0x80);
        assert_eq!(wire[1] & 0x80, 0x80);
        let (at, length) = match wire[1] & 0x7f {
            126 => (4, u16::from_be_bytes([wire[2], wire[3]]) as usize),
            127 => (
                10,
                u64::from_be_bytes(wire[2..10].try_into().unwrap()) as usize,
            ),
            n => (2, n as usize),
        };
        let mask: [u8; 4] = wire[at..at + 4].try_into().unwrap();
        let mut payload = wire[at + 4..at + 4 + length].to_vec();
        for (i, byte) in payload.iter_mut().enumerate() {
            *byte ^= mask[i % 4];
        }
        frames.push((wire[0] & 0x0f, payload));
        wire = &wire[at + 4 + length..];
    }
    frames
}

fn letters(n: usize) -> Vec<u8> {
    (0..n).map(|i| b'A' + (i % 26) as u8).collect()
}

#[test]
fn outgoing_frames_are_masked_and_truncated_to_the_buffer() {
    for size in [0, 1, 7, 8, 9, 125, 126, 200, 65535, 65536, 100_000] {
        let data = letters(size);
        let mut out = BytesMut::new();
        assert_eq!(encode_frame(&mut out, BINARY, &data), size);
        assert_eq!(unmask(&out), [(BINARY, data)]);
    }

    let data = letters(BUFFER + 10);
    let mut out = BytesMut::new();
    let n = encode_frame(&mut out, BINARY, &data);
    assert_eq!(n, BUFFER - 14);
    assert_eq!(out.len(), BUFFER);
    assert_eq!(encode_frame(&mut out, BINARY, &data), 0);

    // less room than twice the header: nothing is queued
    let mut out = BytesMut::zeroed(BUFFER - 11);
    assert_eq!(encode_frame(&mut out, BINARY, b"x"), 0);
    assert_eq!(out.len(), BUFFER - 11);
}

#[test]
fn binary_payloads_are_joined_in_any_chunking() {
    let wire = [
        frame(0x82, &letters(3)),
        frame(0x82, b""),
        frame(0x82, &letters(300)),
        frame(0x82, &letters(70_000)),
    ]
    .concat();
    let expected = [letters(3), letters(300), letters(70_000)].concat();
    for step in [1, 3, 4096, wire.len()] {
        let run = run(&wire, step);
        assert_eq!(run.result, Ok(()));
        assert_eq!(run.mqtt, expected);
    }
}

#[test]
fn ping_is_answered() {
    let wire = [frame(0x89, b"hi"), frame(0x89, b""), frame(0x82, b"m")].concat();
    let run = run(&wire, 1);
    assert_eq!(run.result, Ok(()));
    assert_eq!(
        unmask(&run.out),
        [(PONG, b"hi".to_vec()), (PONG, Vec::new())]
    );
    assert_eq!(run.mqtt, b"m".as_slice());
}

#[test]
fn text_and_pong_are_skipped() {
    let wire = [
        frame(0x81, &letters(200)),
        frame(0x8a, b"p"),
        frame(0x82, b"m"),
    ]
    .concat();
    let run = run(&wire, 9);
    assert_eq!(run.result, Ok(()));
    assert_eq!(run.mqtt, b"m".as_slice());
    assert!(run.out.is_empty());
}

#[test]
fn a_close_ends_it_with_the_code_and_the_reason() {
    let closed = |code, reason: &str| {
        Err(WsError::Closed {
            code,
            reason: reason.into(),
        })
    };
    assert_eq!(run(&frame(0x88, b""), 1).result, closed(None, ""));
    assert_eq!(
        run(&frame(0x88, &[3, 232]), 1).result,
        closed(Some(1000), "")
    );
    assert_eq!(
        run(&frame(0x88, b"\x03\xe9bye\x1b"), 1).result,
        closed(Some(1001), "bye?")
    );
}

#[test]
fn frames_that_violate_the_protocol_are_errors() {
    let cases: [&[u8]; 9] = [
        &[0xc2, 0],
        &[0x02, 0],
        &[0x80, 0],
        &[0x83, 0],
        &[0x8b, 0],
        &[0x82, 0x81, 0, 0, 0, 0, 0],
        &[0x89, 126, 0, 126],
        &[0x88, 127],
        &[0x88, 1, 0],
    ];
    for wire in cases {
        assert!(
            matches!(run(wire, 1).result, Err(WsError::Protocol(_))),
            "{wire:?}"
        );
    }
}

#[test]
fn a_frame_beyond_the_inbound_limit_is_too_big() {
    let mut decoder = Decoder::default();
    let mut input = BytesMut::from(frame(0x82, &letters(5000)).as_slice());
    let (mut mqtt, mut out) = (BytesMut::new(), BytesMut::new());
    assert_eq!(
        decoder.decode(&mut input, &mut mqtt, 4096, &mut out),
        Err(WsError::TooBig)
    );
}

// the example of RFC 6455 1.3, which is what C computes
#[test]
fn the_accept_value_is_that_of_the_rfc() {
    assert_eq!(
        accept_value("dGhlIHNhbXBsZSBub25jZQ=="),
        "s3pPLMBiTxaQ9kYGzzhZRbK+xOo="
    );
}

fn reply(text: &str, step: usize) -> (Result<bool, WsError>, BytesMut) {
    let (mut handshake, request) = Handshake::new("h");
    let key = request
        .split("Sec-WebSocket-Key: ")
        .nth(1)
        .and_then(|r| r.split("\r\n").next())
        .unwrap();
    let text = text.replace("@", &accept_value(key));
    let mut input = BytesMut::new();
    let mut result = Ok(false);
    for part in text.as_bytes().chunks(step) {
        input.extend_from_slice(part);
        result = handshake.parse(&mut input);
        if result != Ok(false) {
            break;
        }
    }
    (result, input)
}

#[test]
fn only_a_whole_upgrade_with_our_key_is_accepted() {
    let good = "HTTP/1.1 101 Switching\r\nUpgrade: websocket\r\nSec-WebSocket-Accept:  @ \r\n\r\n";
    for step in [1, 5, 200] {
        assert_eq!(reply(good, step).0, Ok(true));
    }
    let (result, rest) = reply(&format!("{good}tail"), 500);
    assert_eq!((result, rest.as_ref()), (Ok(true), b"tail".as_slice()));

    let error = |text: &str| match reply(text, 500).0 {
        Err(WsError::Protocol(e)) => e,
        other => panic!("{text}: {other:?}"),
    };
    assert_eq!(
        error("HTTP/1.0 502 Bad Gateway\r\nServer: px\r\nX:\r\n\r\n"),
        "HTTP return code not 101. Received 502 with msg \"Bad Gateway\" (server: \"px\")."
    );
    assert!(error("HTTP/1.0 101 x\r\nSec-WebSocket-Accept: @\r\n\r\n").contains("HTTP/1.1"));
    assert!(error("HTTP/1.1 101 x\r\n\r\n").contains("Missing"));
    assert!(
        error("HTTP/1.1 101 x\r\nSec-WebSocket-Accept: @\r\nSec-WebSocket-Accept: no\r\n\r\n")
            .contains("NONCE")
    );
    error("HTTP/2 101 x\r\n\r\n");
    error("HTTP/1.1 101\r\n\r\n");
    error("HTTP/1.1 999 x\r\n\r\n");
    error("HTTP/1.1 101 x\r\nnocolon\r\n\r\n");
    error(&format!("HTTP/1.1 101 x\r\n{}: v\r\n\r\n", "n".repeat(257)));
    error(&format!(
        "HTTP/1.1 101 x\r\nA: {}",
        "v".repeat(MAX_HTTP_LINE)
    ));
    error(&format!("HTTP/1.1 101 x\r\n{}\r\n", "A: b\r\n".repeat(130)));
}
