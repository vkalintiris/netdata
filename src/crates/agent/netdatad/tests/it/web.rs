// SPDX-License-Identifier: GPL-3.0-or-later
//! The web server of the daemon.

use std::net::TcpStream;

use crate::agent::{Agent, exchange};

/// An endpoint that nothing was joined to does not exist for clients.
#[test]
fn every_route_has_a_handler() {
    const UNKNOWN: &str = "Unsupported API command";
    let agent = Agent::new();
    let running = agent.start();
    assert!(agent.get("/api/v1/nothing").1.contains(UNKNOWN));
    for route in nd_api::ROUTES {
        let version = format!("{:?}", route.version).to_lowercase();
        let path = format!("/api/{version}/{}", route.path);
        let (_, body) = agent.get(&path);
        assert!(!body.contains(UNKNOWN), "{path}: {body}");
    }
    running.stop();
}

/// The other tests use a socket of Unix where there is one.
#[test]
fn it_says_which_port_the_system_gave_it() {
    let agent = Agent::new();
    agent.configure("[web]\n bind to = 127.0.0.1:0\n");
    let running = agent.start();
    let stream = TcpStream::connect(agent.tcp_address()).unwrap();
    let (head, _) = exchange(stream, "GET /api/v3/info", "", "");
    assert!(head.starts_with("HTTP/1.1 200"), "{head}");
    running.stop();
}
