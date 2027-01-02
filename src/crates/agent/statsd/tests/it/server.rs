// SPDX-License-Identifier: GPL-3.0-or-later
//! The sockets: what arrives over UDP, TCP and unix sockets, and what cannot be bound.

use std::{net::SocketAddr, sync::Arc};

use nd_statsd::{Apps, Flush, Options, Server, Statsd};
use parking_lot::Mutex;
use tokio::{io::AsyncWriteExt, net::TcpStream, task::JoinHandle};

use crate::chart;

/// A server on ports of its own, running.
struct Running {
    udp: SocketAddr,
    tcp: SocketAddr,
    statsd: Arc<Mutex<Statsd>>,
    task: JoinHandle<std::io::Result<()>>,
    /// The second of the last flush.
    now: i64,
}

impl Running {
    fn start(options: Options) -> Self {
        let options = Options {
            internal_charts: false,
            ..options
        };
        let server = Server::bind(&options).unwrap();
        let addresses = server.local_addresses();
        let udp = addresses.iter().find(|a| a.0).unwrap().1;
        let tcp = addresses.iter().find(|a| !a.0).unwrap().1;
        let statsd = Arc::new(Mutex::new(Statsd::new(options, Apps::default())));
        let task = tokio::spawn(server.run(statsd.clone()));
        Self {
            udp,
            tcp,
            statsd,
            task,
            now: 0,
        }
    }

    /// Flushes until the total of the counter `name` is `total`.
    async fn counts(&mut self, name: &str, total: i64) {
        let id = format!("statsd_{name}.counter");
        let what = format!("{total} in {id}");
        let total_of = |flush: &Flush| chart(flush, &id).and_then(|u| u.values[0]);
        nd_test::wait_until_async(&what, || {
            self.now += 1;
            total_of(&self.statsd.lock().flush(self.now)) == Some(total)
        })
        .await;
    }

    async fn connect(&self) -> TcpStream {
        TcpStream::connect(self.tcp).await.unwrap()
    }
}

impl Drop for Running {
    fn drop(&mut self) {
        self.task.abort();
    }
}

fn on(bind_to: &str) -> Options {
    Options {
        bind_to: bind_to.into(),
        ..Options::default()
    }
}

const LOOPBACK: &str = "udp:127.0.0.1:0 tcp:127.0.0.1:0";

#[tokio::test]
async fn a_datagram_is_counted() {
    let mut server = Running::start(on(LOOPBACK));
    assert_eq!(server.statsd.lock().traffic(), None);
    let sender = tokio::net::UdpSocket::bind("127.0.0.1:0").await.unwrap();
    sender.send_to(b"u:1|c\nu:1|c", server.udp).await.unwrap();
    server.counts("u", 2).await;
    assert_eq!(server.statsd.lock().traffic(), Some((11, 0)));
}

#[tokio::test]
async fn a_line_that_is_split_between_packets_counts_once() {
    let mut server = Running::start(on(LOOPBACK));
    let mut stream = server.connect().await;
    stream.write_all(b"t:1|c\nt:").await.unwrap();
    server.counts("t", 1).await;
    stream.write_all(b"2|c\n").await.unwrap();
    server.counts("t", 3).await;
}

#[tokio::test]
async fn a_silent_connection_is_closed_and_its_last_line_needs_no_newline() {
    let mut server = Running::start(Options {
        tcp_idle_timeout: 1,
        ..on(LOOPBACK)
    });
    let mut stream = server.connect().await;
    stream.write_all(b"t:4|c").await.unwrap();
    // only the close of the server can end the line, as this side stays open
    server.counts("t", 4).await;
}

/// As `echo "t:4|c" | nc` does it.
#[tokio::test]
async fn the_last_line_of_a_client_that_leaves_counts() {
    let mut server = Running::start(on(LOOPBACK));
    let mut stream = server.connect().await;
    stream.write_all(b"t:4|c").await.unwrap();
    drop(stream);
    server.counts("t", 4).await;
}

#[tokio::test]
async fn a_line_that_does_not_fit_the_buffer_ends_the_connection() {
    let mut server = Running::start(on(LOOPBACK));
    let mut stream = server.connect().await;
    let mut long = b"y:1|c|#family:".to_vec();
    long.resize(70_000, b'f');
    // the server may close before everything is written
    let _ = stream.write_all(&long).await;
    server.counts("y", 1).await;
}

/// Where there is none, as on Windows, the entry is refused and the others serve.
#[cfg(unix)]
#[tokio::test]
async fn a_unix_socket_is_served() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("statsd.sock");
    let mut server = Running::start(on(&format!("{LOOPBACK} unix:{}", path.display())));
    let mut stream = tokio::net::UnixStream::connect(&path).await.unwrap();
    stream.write_all(b"x:1|c\n").await.unwrap();
    server.counts("x", 1).await;
}

/// A second daemon must not take the port of the first.
#[test]
fn a_taken_port_is_refused() {
    let first = Server::bind(&on("tcp:127.0.0.1:0")).unwrap();
    let port = first.local_addresses()[0].1.port();
    assert!(Server::bind(&on(&format!("tcp:127.0.0.1:{port}"))).is_err());
}
