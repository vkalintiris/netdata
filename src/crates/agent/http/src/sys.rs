//! Names of hosts and services, asked of all systems in the same way.

use std::net::SocketAddr;

use dns_lookup::{AddrInfoHints, getaddrinfo, getnameinfo};

use crate::system::{AF_INET, AI_PASSIVE, NI_NAMEREQD, SOCK_DGRAM, SOCK_STREAM};

/// The name of an address, only when it has one.
pub(crate) fn reverse_lookup(addr: SocketAddr) -> Option<String> {
    getnameinfo(&addr, NI_NAMEREQD)
        .ok()
        .map(|(host, _service)| host)
}

/// The port of a service name from the services database.
pub(crate) fn service_port(name: &str, udp: bool) -> Option<u16> {
    let hints = AddrInfoHints {
        flags: AI_PASSIVE,
        address: AF_INET,
        socktype: if udp { SOCK_DGRAM } else { SOCK_STREAM },
        protocol: 0,
    };
    let mut entries = getaddrinfo(None, Some(name), Some(hints)).ok()?;
    entries.find_map(Result::ok).map(|e| e.sockaddr.port())
}

#[cfg(test)]
mod tests {
    use std::io::Write;
    use std::net::{Shutdown, TcpListener, TcpStream};
    use std::time::Duration;

    use crate::system::peer_closed;

    fn pair() -> (TcpStream, TcpStream) {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let client = TcpStream::connect(listener.local_addr().unwrap()).unwrap();
        let server = listener.accept().unwrap().0;
        // as the sockets of the server are
        server.set_nonblocking(true).unwrap();
        (client, server)
    }

    #[track_caller]
    fn wait_for_the_end(server: &TcpStream) {
        nd_test::wait_until("the end of the client", || peer_closed(server));
    }

    #[test]
    fn a_client_that_has_gone_away_is_noticed() {
        let (client, server) = pair();
        assert!(!peer_closed(&server));
        client.shutdown(Shutdown::Write).unwrap();
        wait_for_the_end(&server);

        // also behind bytes that nobody has read
        let (mut client, server) = pair();
        client.write_all(b"more").unwrap();
        // the bytes may not be there yet, then this sees less but does not fail
        std::thread::sleep(Duration::from_millis(50));
        assert!(!peer_closed(&server));
        drop(client);
        // Server 2016 does not tell the state of a connection, so there the end hides behind those bytes
        if crate::system::sees_past_unread(&server) {
            wait_for_the_end(&server);
        }

        // a reset, which a close with no linger sends
        let (client, server) = pair();
        socket2::SockRef::from(&client)
            .set_linger(Some(Duration::ZERO))
            .unwrap();
        drop(client);
        wait_for_the_end(&server);
    }
}
