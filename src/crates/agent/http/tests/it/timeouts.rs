// SPDX-License-Identifier: GPL-3.0-or-later
//! Who is too slow with a request is closed.

use std::time::Duration;

use crate::client::exchange;
use crate::site::start;

#[test]
fn an_incomplete_request_times_out() {
    let server = start(|c| c.first_request_timeout = Duration::from_millis(200));
    // an incomplete request does not outlive the first request timeout
    let reply = exchange(server.tcp, b"GET /");
    assert!(reply.is_empty());
}

#[test]
fn the_idle_timeout_covers_an_unfinished_first_request() {
    let server = start(|c| {
        c.first_request_timeout = Duration::ZERO;
        c.idle_timeout = Duration::from_millis(200);
    });
    // half a request line, and the start of a TLS handshake
    for (address, bytes) in [
        (server.tcp, &b"GET / HT"[..]),
        (server.forced, &b"\x16\x03\x01"[..]),
    ] {
        assert!(exchange(address, bytes).is_empty());
    }
}
