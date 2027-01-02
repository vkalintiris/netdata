// SPDX-License-Identifier: GPL-3.0-or-later
//! What is bound, who may connect to it, and TLS.

use std::io::{BufRead, BufReader, Read, Write};
use std::net::{SocketAddr, TcpStream};
#[cfg(unix)]
use std::os::unix::net::UnixStream;
use std::process::Stdio;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use nd_http::{AccessPattern, Config, Request, Response, Server, TlsConfig};
use nd_test::{Running, in_time};

use crate::client::{connect, exchange, get, read_response, split, status};
use crate::site::{start, tls_client};

/// A server that wants `address`, where one listens, is told why it does not get it.
fn assert_taken(address: SocketAddr) {
    let config = Config {
        bind_to: address.to_string(),
        ..Config::default()
    };
    let handler = Arc::new(|_: &Request, _: &mut Response| {});
    let error = Server::bind(config, handler).err().unwrap().to_string();
    assert!(error.contains("Is Netdata already running?"), "{error}");
}

#[test]
fn a_second_server_on_the_port_fails() {
    let server = start(|_| {});
    assert_taken(server.tcp);
}

/// The daemon of [`a_daemon_gets_its_port_back_after_a_restart_under_load`], a program of its own: it serves until its
/// input ends.
fn daemon(bind_to: String) {
    let handler = Arc::new(|_: &Request, resp: &mut Response| {
        resp.text(200, "x".repeat(256 * 1024));
    });
    let config = Config {
        bind_to,
        ..Config::default()
    };
    let runtime = tokio::runtime::Runtime::new().unwrap();
    let _guard = runtime.enter();
    let server = Server::bind(config, handler).unwrap();
    println!("\nlistening {}", server.listeners()[0].address.unwrap());
    runtime.block_on(server.run(async {
        let rest = tokio::task::spawn_blocking(|| std::io::stdin().read_to_end(&mut Vec::new()));
        let _ = rest.await;
    }));
}

/// A daemon that ends, cleanly or not, while clients are connected is followed by one that gets its port, and no other
/// program gets it while one listens.
#[test]
fn a_daemon_gets_its_port_back_after_a_restart_under_load() {
    if let Some(bind_to) = nd_test::part() {
        return daemon(bind_to);
    }
    let this = nd_test::this_test!();
    let start_daemon = |bind_to: &str| {
        // the part of the process is the address that its server binds
        let mut command = this.as_part(bind_to);
        command.stdin(Stdio::piped()).stdout(Stdio::piped());
        let mut child = Running::start(&mut command);
        let mut lines = BufReader::new(child.stdout.take().unwrap()).lines();
        let (address, lines) = in_time("the daemon to listen", move || {
            let address = lines.find_map(|line| {
                let line = line.unwrap();
                let address = line.strip_prefix("listening ")?;
                Some(address.parse::<SocketAddr>().unwrap())
            });
            (address, lines)
        });
        (child, address.expect("the daemon did not start"), lines)
    };

    let (mut child, address, mut lines) = start_daemon("127.0.0.1:0");
    let over = Arc::new(AtomicBool::new(false));
    // some read their answers, some leave them
    let clients: Vec<_> = (0..8)
        .map(|n| {
            let over = over.clone();
            std::thread::spawn(move || {
                let mut kept = Vec::new();
                while !over.load(Ordering::Relaxed) {
                    let limit = Duration::from_millis(200);
                    let Ok(mut stream) = TcpStream::connect_timeout(&address, limit) else {
                        continue;
                    };
                    let _ = stream.set_read_timeout(Some(limit));
                    let _ = stream.write_all(b"GET /api/v1/x HTTP/1.1\r\n\r\n");
                    if n % 2 == 0 {
                        let _ = stream.read_to_end(&mut Vec::new());
                    } else {
                        kept.push(stream);
                        if kept.len() > 4 {
                            kept.remove(0);
                        }
                    }
                }
            })
        })
        .collect();

    for round in 0..100 {
        assert_eq!(status(&get(address, "/api/v1/x").0), 200, "{round}");
        if round % 25 == 0 {
            assert_taken(address);
        }
        if round % 2 == 0 {
            child.kill().unwrap();
        } else {
            drop(child.stdin.take());
        }
        // what it still says must be read for it to end
        in_time("the end of its output", move || lines.for_each(drop));
        child.end();
        (child, _, lines) = start_daemon(&address.to_string());
    }
    over.store(true, Ordering::Relaxed);
    clients.into_iter().for_each(|c| c.join().unwrap());
    // before the end of its output is dropped, so that it never writes to a closed pipe
    child.kill().unwrap();
    child.end();
}

#[test]
fn a_client_that_is_not_on_the_list_is_refused() {
    let server = start(|c| {
        c.access.dashboard = AccessPattern::new("10.*", "no");
        c.access.registry = AccessPattern::new("10.*", "no");
        c.access.badges = AccessPattern::new("10.*", "no");
        c.access.management = AccessPattern::new("10.*", "no");
        c.access.netdata_conf = AccessPattern::new("10.*", "no");
        c.access.streaming = AccessPattern::new("!localhost *", "no");
    });
    let (header, body) = get(server.tcp, "/api/v1/info");
    assert_eq!(status(&header), 451);
    assert_eq!(body, "You need to be authorized to access this resource");
    // STREAM refusals have no header at all
    let reply = exchange(server.tcp, b"STREAM key=1 HTTP/1.1\r\n\r\n");
    assert_eq!(reply, b"You need to be authorized to access this resource");
}

#[test]
fn a_connection_that_is_not_allowed_is_closed_without_an_answer() {
    let closed = start(|c| c.access.connections = AccessPattern::new("10.*", "no"));
    let mut stream = connect(closed.tcp);
    let _ = stream.write_all(b"GET / HTTP/1.1\r\n\r\n");
    assert!(matches!(stream.read(&mut [0]), Ok(0) | Err(_)));
}

#[cfg(unix)]
#[test]
fn a_unix_socket_serves_requests() {
    let server = start(|_| {});
    let mut stream = UnixStream::connect(&server.unix).unwrap();
    stream
        .write_all(b"GET /netdata.conf HTTP/1.1\r\n\r\n")
        .unwrap();
    let mut reply = Vec::new();
    stream.read_to_end(&mut reply).unwrap();
    assert_eq!(split(&reply).1, b"[web]\n");
}

#[test]
fn a_port_that_demands_tls_redirects_plain_requests() {
    let server = start(|_| {});
    let reply = exchange(
        server.forced,
        b"GET /api/v1/x?q HTTP/1.1\r\nHost: h:1\r\n\r\n",
    );
    let (header, body) = split(&reply);
    assert!(header.starts_with("HTTP/1.1 399 Redirection\r\nLocation: https://h:1/api/v1/x?q\r\n"));
    assert!(!header.contains("Connection:"));
    assert!(body.starts_with(b"<!DOCTYPE html><!-- SPDX"));
    assert_eq!(server.log.lock().unwrap().as_slice(), [301]);

    let mut tls = tls_client(&server);
    tls.write_all(b"GET /api/v1/x HTTP/1.1\r\nConnection: keep-alive\r\n\r\n")
        .unwrap();
    let (header, body) = read_response(&mut tls);
    assert_eq!(status(&header), 200);
    assert_eq!(body, b"local V1 Some(\"x\")  ");
}

#[test]
fn an_unusable_certificate_leaves_the_server_plain() {
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("broken.pem");
    std::fs::write(&file, "not a certificate").unwrap();
    let server = start(|c| {
        c.tls = Some(TlsConfig {
            key: file.clone(),
            certificate: file.clone(),
            version: "1.3".into(),
            ciphers: "none".into(),
        });
    });
    let (header, _) = get(server.tcp, "/api/v1/x");
    assert_eq!(status(&header), 200);
}
