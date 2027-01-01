// SPDX-License-Identifier: GPL-3.0-or-later
//! Finds the sockets of this very test, in the ways that need no privileges.

use std::io::Write;
use std::net::{SocketAddr, TcpListener, TcpStream, UdpSocket};

use local_sockets::{Direction, Protocol, Query, Queues, Snapshot, Socket, State};

/// Windows tells nothing of queues and round trip times.
const MEASURED: bool = !cfg!(windows);

/// macOS tells nothing of round trip times and retransmissions.
const TCP_INFO: bool = MEASURED && !cfg!(target_os = "macos");

/// Whether the kernel is asked over netlink. Only Linux has two ways.
const WAYS: &[bool] = if cfg!(target_os = "linux") {
    &[true, false]
} else {
    &[true]
};

/// TCP and UDP have ports of their own: a socket of another program can have the same address in the other.
fn find(snapshot: &Snapshot, protocol: Protocol, local: SocketAddr) -> &Socket {
    let mut found = snapshot
        .sockets
        .iter()
        .filter(|socket| socket.entry.protocol == protocol && socket.entry.local == local)
        .filter(|socket| {
            // the accepted side has the same local address as the listener
            socket.direction != Direction::LocalInbound
        });
    let socket = found.next().unwrap();
    assert!(found.next().is_none());
    socket
}

#[test]
fn finds_a_connection_and_its_listener() {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let mut caller = TcpStream::connect(listener.local_addr().unwrap()).unwrap();
    let (accepted, _) = listener.accept().unwrap();
    let udp = UdpSocket::bind("127.0.0.1:0").unwrap();
    caller.write_all(b"unread").unwrap();
    // a loaded system may deliver it a while after the write returns
    accepted.peek(&mut [0]).unwrap();

    for &netlink in WAYS {
        let query = Query {
            netlink,
            namespaces: false,
            ..Query::everything()
        };
        let snapshot = query.run().unwrap();

        let found = find(&snapshot, Protocol::Tcp, listener.local_addr().unwrap());
        assert_eq!(found.direction, Direction::Listen);
        assert_eq!(found.entry.state, State::Listen);
        assert_eq!(found.entry.namespace, snapshot.own_namespace);
        match found.entry.queues {
            Queues::Listener {
                waiting: 0,
                backlog,
            } => assert!(MEASURED && backlog.is_some() == netlink),
            queues => assert!(!MEASURED && queues == Queues::Unknown, "{queues:?}"),
        }
        assert_eq!(found.process.as_ref().unwrap().pid, std::process::id());
        assert!(found.command_line().contains("own_sockets"));
        assert!(found.identity().unwrap().start_time > 0);

        let found = find(&snapshot, Protocol::Tcp, caller.local_addr().unwrap());
        assert_eq!(found.direction, Direction::LocalOutbound);
        assert_eq!(found.entry.remote, listener.local_addr().unwrap());
        assert_eq!(found.entry.tcp_info.is_some(), netlink && TCP_INFO);

        let found = snapshot
            .sockets
            .iter()
            .find(|socket| socket.entry.remote == caller.local_addr().unwrap())
            .unwrap();
        assert_eq!(found.entry.local, accepted.local_addr().unwrap());
        assert_eq!(found.direction, Direction::LocalInbound);
        let unread = Queues::Data {
            receive: 6,
            send: 0,
        };
        let queues = if MEASURED { unread } else { Queues::Unknown };
        assert_eq!(found.entry.queues, queues);

        let found = find(&snapshot, Protocol::Udp, udp.local_addr().unwrap());
        assert_eq!(found.direction, Direction::Listen);
    }
}

/// FreeBSD makes such listeners only when asked to.
#[cfg(any(target_os = "linux", target_os = "macos"))]
#[test]
fn a_caller_of_ipv4_of_a_listener_of_both_families_is_local() {
    let listener = TcpListener::bind("[::]:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    let caller = TcpStream::connect(("127.0.0.1", port)).unwrap();
    let (accepted, _) = listener.accept().unwrap();

    let query = Query {
        namespaces: false,
        ..Query::everything()
    };
    let snapshot = query.run().unwrap();

    let found = find(&snapshot, Protocol::Tcp, listener.local_addr().unwrap());
    assert_eq!(found.direction, Direction::Listen);
    assert!(found.is_dual_stack());

    let found = find(&snapshot, Protocol::Tcp, caller.local_addr().unwrap());
    assert_eq!(found.direction, Direction::LocalOutbound);

    // the accepted side is a socket of IPv6
    let local = accepted.local_addr().unwrap();
    assert!(local.is_ipv6());
    let found = snapshot.sockets.iter().find(|s| s.entry.local == local);
    assert_eq!(found.unwrap().direction, Direction::LocalInbound);
}

#[test]
fn a_query_for_listeners_gets_no_connections() {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let caller = TcpStream::connect(listener.local_addr().unwrap()).unwrap();
    for &netlink in WAYS {
        let query = Query {
            netlink,
            namespaces: false,
            ..Query::listeners()
        };
        let snapshot = query.run().unwrap();
        find(&snapshot, Protocol::Tcp, listener.local_addr().unwrap());
        let caller = caller.local_addr().unwrap();
        assert!(
            snapshot
                .sockets
                .iter()
                .all(|s| s.entry.protocol != Protocol::Tcp || s.entry.local != caller)
        );
        assert!(
            snapshot
                .sockets
                .iter()
                .all(|s| s.direction == Direction::Listen)
        );
    }
}
