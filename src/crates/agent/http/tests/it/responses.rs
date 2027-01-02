// SPDX-License-Identifier: GPL-3.0-or-later
//! What the server answers: headers, errors, kept connections, compression, and the record of a request.

use std::io::{Read, Write};
use std::time::Duration;

use nd_test::wait_until;

use crate::client::{connect, exchange, get, read_response, split, status, unchunk};
use crate::site::start;

#[test]
fn the_headers_are_those_of_c() {
    let server = start(|_| {});
    let reply = exchange(
        server.tcp,
        b"GET /api/v1/info?x=1 HTTP/1.1\r\nOrigin: http://a\r\n\
          X-Transaction-ID: 5a3e7b1c9d244f6a8b0e2c71d9f4a6e3\r\n\r\n",
    );
    let (header, body) = split(&reply);
    let body = std::str::from_utf8(body).unwrap();
    assert_eq!(body, "local V1 Some(\"info\") ?x=1 ");
    let date = header
        .split("Date: ")
        .nth(1)
        .unwrap()
        .split("\r\n")
        .next()
        .unwrap();
    // the header block of web_client_build_http_header()
    let expected = format!(
        "HTTP/1.1 200 OK\r\nConnection: close\r\nServer: Netdata Embedded HTTP Server v1\r\n\
         Access-Control-Allow-Origin: http://a\r\nAccess-Control-Allow-Credentials: true\r\n\
         Date: {date}\r\nContent-Type: text/plain; charset=utf-8\r\n\
         Cache-Control: no-cache, no-store, must-revalidate\r\nPragma: no-cache\r\n\
         Expires: {date}\r\nContent-Length: {}\r\n\
         X-Transaction-ID: 5a3e7b1c9d244f6a8b0e2c71d9f4a6e3\r\n\r\n",
        body.len()
    );
    assert_eq!(header, expected);
}

#[test]
fn options_say_what_a_browser_may_send() {
    let server = start(|_| {});
    let reply = exchange(server.tcp, b"OPTIONS /mcp HTTP/1.1\r\n\r\n");
    let (header, body) = split(&reply);
    assert_eq!(body, b"OK");
    assert!(
        header.contains(", authorization, mcp-protocol-version, mcp-session-id, last-event-id\r\n")
    );
    assert!(header.contains("Access-Control-Max-Age: 1209600\r\n"));
    assert!(!header.contains("Cache-Control"));
}

#[test]
fn a_request_that_cannot_be_served_is_told_why() {
    let server = start(|_| {});
    let reply = exchange(server.tcp, b"HEAD / HTTP/1.1\r\n\r\n");
    let (header, body) = split(&reply);
    assert_eq!(status(&header), 400);
    assert_eq!(body, b"HTTP method requested is not supported...\r\n");

    let (header, body) = get(server.tcp, "/api/v9/x");
    assert_eq!(
        (status(&header), body.as_str()),
        (404, "Unsupported API version: v9")
    );
    let (header, body) = get(server.tcp, "/api");
    assert_eq!(
        (status(&header), body.as_str()),
        (400, "Which API version?")
    );
    let (header, body) = get(server.tcp, "/host/<x>/y");
    assert_eq!(status(&header), 404);
    assert_eq!(
        body,
        "This netdata does not maintain a database for host: &lt;x&gt;"
    );
}

#[test]
fn a_connection_is_kept_only_if_the_client_asks() {
    let server = start(|_| {});
    let mut stream = connect(server.tcp);
    for n in 0..3 {
        write!(
            stream,
            "GET /api/v2/{n} HTTP/1.1\r\nConnection: keep-alive\r\n\r\n"
        )
        .unwrap();
        let (header, body) = read_response(&mut stream);
        assert!(header.contains("Connection: keep-alive\r\n"));
        assert_eq!(body, format!("local V2 Some(\"{n}\")  ").as_bytes());
    }
    stream
        .write_all(b"POST /api/v3/p HTTP/1.1\r\nContent-Length: 4\r\n\r\n")
        .unwrap();
    // the body comes on its own; if it is not late enough, this only tests less
    std::thread::sleep(Duration::from_millis(50));
    stream.write_all(b"body").unwrap();
    let (header, body) = read_response(&mut stream);
    assert!(header.contains("Connection: close\r\n"));
    assert_eq!(body, b"local V3 Some(\"p\")  body");
    assert_eq!(stream.read(&mut [0]).unwrap(), 0);
}

#[test]
fn a_large_answer_goes_as_gzip_in_chunks() {
    let server = start(|_| {});
    let reply = exchange(
        server.tcp,
        b"GET /api/v1/big HTTP/1.1\r\nAccept-Encoding: deflate, gzip\r\n\r\n",
    );
    let (header, body) = split(&reply);
    assert!(header.contains("Content-Encoding: gzip\r\nTransfer-Encoding: chunked\r\n"));
    assert!(!header.contains("Content-Length"));
    let compressed = unchunk(body);
    let mut plain = Vec::new();
    flate2::read::GzDecoder::new(&compressed[..])
        .read_to_end(&mut plain)
        .unwrap();
    assert_eq!(plain, b"0123456789".repeat(20_000));
}

#[test]
fn the_access_log_has_the_sizes_of_an_answer() {
    let server = start(|_| {});
    let reply = exchange(
        server.tcp,
        b"GET /api/v1/big HTTP/1.1\r\nAccept-Encoding: gzip\r\n\r\n",
    );
    let compressed = unchunk(split(&reply).1).len();
    wait_until("the record", || !server.records.lock().unwrap().is_empty());
    // `sent` is the compressed body alone, as in web_client_log_completed_request()
    let expected = ("/api/v1/big".into(), 200, 200_000, compressed, reply.len());
    assert_eq!(server.records.lock().unwrap()[0], expected);
}

#[test]
fn a_handler_that_panics_is_answered() {
    let server = start(|_| {});
    for path in ["/api/v1/panic", "/api/v1/panic-later"] {
        let (header, _) = get(server.tcp, path);
        assert_eq!(status(&header), 500, "{path}");
    }
}

const KEEP: &str = "GET /api/v1/me HTTP/1.1\r\nConnection: keep-alive\r\n\r\n";

#[test]
fn a_second_request_in_one_write_is_not_lost() {
    let server = start(|_| {});
    let post = "POST /api/v1/me HTTP/1.1\r\nConnection: keep-alive\r\nContent-Length: 2\r\n\r\nab";
    for first in [KEEP, post] {
        let both = [first, KEEP].concat();
        // the first is answered, and the client is told to ask again for the second
        let reply = exchange(server.tcp, both.as_bytes());
        let reply = String::from_utf8(reply).unwrap();
        assert_eq!(reply.matches("HTTP/1.1 200 ").count(), 1, "{reply}");
        assert!(reply.contains("\r\nConnection: close\r\n"), "{reply}");
    }
}

#[test]
fn a_body_in_chunks_is_refused_at_once() {
    let server = start(|_| {});
    let request = b"POST /api/v1/me HTTP/1.1\r\nTransfer-Encoding: chunked\r\n\r\n2\r\nab\r\n";
    let reply = exchange(server.tcp, request);
    assert!(reply.starts_with(b"HTTP/1.1 411 Length Required\r\n"));
}

#[test]
fn a_client_that_asks_is_told_to_go_on() {
    let server = start(|_| {});
    let mut stream = connect(server.tcp);
    let request = "POST /api/v1/me HTTP/1.1\r\nExpect: 100-continue\r\nContent-Length: 2\r\n\r\n";
    stream.write_all(request.as_bytes()).unwrap();
    let mut word = [0; 25];
    stream.read_exact(&mut word).unwrap();
    assert_eq!(&word, b"HTTP/1.1 100 Continue\r\n\r\n");
    stream.write_all(b"ab").unwrap();
    let mut reply = Vec::new();
    stream.read_to_end(&mut reply).unwrap();
    let (header, body) = split(&reply);
    assert_eq!(status(&header), 200);
    assert!(body.ends_with(b" ab"));
}
