//! Tests against a small agent stand-in: a tokio `UnixListener` speaking the
//! same frames.

use std::os::fd::{AsRawFd, RawFd};
use std::path::{Path, PathBuf};
use std::time::Duration;

use prost::Message;
use tokio::io::{AsyncReadExt, AsyncWriteExt};

use crate::{Channel, Config, DetachReason, Event, Identity, PassedConnection, RefusedReason, pb};

const WAIT: Duration = Duration::from_secs(10);

fn config(socket: &Path) -> Config {
    Config {
        socket: socket.to_path_buf(),
        name: "test".to_string(),
        accepts_links: false,
    }
}

fn links_config(socket: &Path) -> Config {
    Config {
        accepts_links: true,
        ..config(socket)
    }
}

fn identity() -> Identity {
    Identity {
        machine_guid: "11111111-2222-3333-4444-555555555555".to_string(),
        hostname: "stand-in".to_string(),
        agent_version: "v0.0.0-test".to_string(),
    }
}

fn socket_path(dir: &tempfile::TempDir) -> PathBuf {
    dir.path().join("channel.sock")
}

async fn read_frame(stream: &mut tokio::net::UnixStream) -> pb::Frame {
    let mut len = [0u8; 4];
    stream.read_exact(&mut len).await.unwrap();

    let mut buf = vec![0u8; u32::from_be_bytes(len) as usize];
    stream.read_exact(&mut buf).await.unwrap();
    pb::Frame::decode(buf.as_slice()).unwrap()
}

async fn write_frame(stream: &mut tokio::net::UnixStream, frame: pb::Frame) {
    stream
        .write_all(&crate::frame::encode(&frame))
        .await
        .unwrap();
}

/// Accepts one engine, checks its hello and answers with `body`.
async fn answer_hello(
    listener: &tokio::net::UnixListener,
    body: pb::frame::Body,
) -> tokio::net::UnixStream {
    answer_hello_expecting(listener, body, false).await
}

async fn answer_hello_expecting(
    listener: &tokio::net::UnixListener,
    body: pb::frame::Body,
    accepts_links: bool,
) -> tokio::net::UnixStream {
    let (mut stream, _) = listener.accept().await.unwrap();

    let hello = read_frame(&mut stream).await;
    let Some(pb::frame::Body::Hello(h)) = hello.body else {
        panic!("the first frame is not a hello: {hello:?}");
    };
    assert_eq!((h.version_min, h.version_max), (1, 1));
    assert_eq!(h.name, "test");
    assert_eq!(h.accepts_links, accepts_links);

    write_frame(
        &mut stream,
        pb::Frame {
            id: hello.id,
            body: Some(body),
        },
    )
    .await;
    stream
}

fn welcome() -> pb::frame::Body {
    let id = identity();
    pb::frame::Body::Welcome(pb::Welcome {
        version: 1,
        identity: Some(pb::Identity {
            machine_guid: id.machine_guid,
            hostname: id.hostname,
            agent_version: id.agent_version,
        }),
    })
}

async fn next_event(events: &mut tokio::sync::mpsc::Receiver<Event>) -> Event {
    tokio::time::timeout(WAIT, events.recv())
        .await
        .expect("no event in time")
        .expect("the channel task ended")
}

async fn expect_attached(events: &mut tokio::sync::mpsc::Receiver<Event>) {
    match next_event(events).await {
        Event::Attached(id) => assert_eq!(id, identity()),
        other => panic!("expected attached, got {other:?}"),
    }
}

/// Skips not-found events left from retries and returns the next other one.
async fn next_event_skipping_not_found(events: &mut tokio::sync::mpsc::Receiver<Event>) -> Event {
    loop {
        match next_event(events).await {
            Event::Detached(DetachReason::NotFound) => continue,
            other => return other,
        }
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn attaches() {
    let dir = tempfile::tempdir().unwrap();
    let path = socket_path(&dir);
    let listener = tokio::net::UnixListener::bind(&path).unwrap();

    let (channel, mut events) = Channel::spawn(config(&path));
    let _stream = answer_hello(&listener, welcome()).await;

    expect_attached(&mut events).await;
    assert_eq!(channel.identity(), Some(identity()));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn refused_for_version_then_attaches() {
    let dir = tempfile::tempdir().unwrap();
    let path = socket_path(&dir);
    let listener = tokio::net::UnixListener::bind(&path).unwrap();

    let (channel, mut events) = Channel::spawn(config(&path));

    let refused = pb::frame::Body::Refused(pb::Refused {
        reason: pb::refused::Reason::Version as i32,
        version_min: 2,
        version_max: 2,
    });
    drop(answer_hello(&listener, refused).await);

    match next_event(&mut events).await {
        Event::Detached(DetachReason::Refused {
            reason: RefusedReason::Version,
            version_min: 2,
            version_max: 2,
        }) => {}
        other => panic!("expected a version refusal, got {other:?}"),
    }
    assert_eq!(channel.identity(), None);

    let _stream = answer_hello(&listener, welcome()).await;
    expect_attached(&mut events).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn stand_in_gone_and_back() {
    let dir = tempfile::tempdir().unwrap();
    let path = socket_path(&dir);
    let listener = tokio::net::UnixListener::bind(&path).unwrap();

    let (channel, mut events) = Channel::spawn(config(&path));
    let stream = answer_hello(&listener, welcome()).await;
    expect_attached(&mut events).await;

    drop(stream);
    drop(listener);
    std::fs::remove_file(&path).unwrap();

    match next_event(&mut events).await {
        Event::Detached(DetachReason::Io(e)) => {
            assert_eq!(e.kind(), std::io::ErrorKind::UnexpectedEof)
        }
        other => panic!("expected the connection to end, got {other:?}"),
    }
    assert_eq!(channel.identity(), None);

    let listener = tokio::net::UnixListener::bind(&path).unwrap();
    let _stream = answer_hello(&listener, welcome()).await;

    match next_event_skipping_not_found(&mut events).await {
        Event::Attached(id) => assert_eq!(id, identity()),
        other => panic!("expected attached, got {other:?}"),
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn oversized_frame_and_garbage_are_protocol_errors() {
    let dir = tempfile::tempdir().unwrap();
    let path = socket_path(&dir);
    let listener = tokio::net::UnixListener::bind(&path).unwrap();

    let (_channel, mut events) = Channel::spawn(config(&path));

    let mut stream = answer_hello(&listener, welcome()).await;
    expect_attached(&mut events).await;

    let too_long = (crate::frame::MAX_FRAME as u32 + 1).to_be_bytes();
    stream.write_all(&too_long).await.unwrap();

    match next_event(&mut events).await {
        Event::Detached(DetachReason::Protocol(_)) => {}
        other => panic!("expected a protocol error, got {other:?}"),
    }

    let mut stream2 = answer_hello(&listener, welcome()).await;
    expect_attached(&mut events).await;

    // field 1 with wire type 7, which does not exist
    stream2.write_all(&[0, 0, 0, 2, 0x0f, 0x0f]).await.unwrap();

    match next_event(&mut events).await {
        Event::Detached(DetachReason::Protocol(_)) => {}
        other => panic!("expected a protocol error, got {other:?}"),
    }

    drop(stream);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn no_socket_file_retries_until_it_appears() {
    let dir = tempfile::tempdir().unwrap();
    let path = socket_path(&dir);

    let (_channel, mut events) = Channel::spawn(config(&path));

    for _ in 0..2 {
        match next_event(&mut events).await {
            Event::Detached(DetachReason::NotFound) => {}
            other => panic!("expected not found, got {other:?}"),
        }
    }

    let listener = tokio::net::UnixListener::bind(&path).unwrap();
    let _stream = answer_hello(&listener, welcome()).await;

    match next_event_skipping_not_found(&mut events).await {
        Event::Attached(id) => assert_eq!(id, identity()),
        other => panic!("expected attached, got {other:?}"),
    }
}

#[test]
fn config_from_env_uses_the_run_directory() {
    // the only test that touches the environment
    unsafe {
        std::env::set_var("NETDATA_RUN_DIR", "/run/netdata-test");
    }

    let config = Config::from_env("otel", true).unwrap();
    assert_eq!(
        config.socket,
        PathBuf::from("/run/netdata-test/engine/channel.sock")
    );
    assert_eq!(config.name, "otel");
    assert!(config.accepts_links);
}

// --------------------------------------------------------------------------------------------------------------------
// handing over connections

/// Writes `bytes` with `fd` attached to the first byte, as the agent does.
async fn write_with_fd(stream: &tokio::net::UnixStream, bytes: &[u8], fd: RawFd) {
    let mut iov = libc::iovec {
        iov_base: bytes.as_ptr() as *mut libc::c_void,
        iov_len: bytes.len(),
    };

    let space = unsafe { libc::CMSG_SPACE(std::mem::size_of::<RawFd>() as u32) } as usize;
    let mut control = vec![0u64; space.div_ceil(std::mem::size_of::<u64>())];

    let mut msg: libc::msghdr = unsafe { std::mem::zeroed() };
    msg.msg_iov = &mut iov;
    msg.msg_iovlen = 1;
    msg.msg_control = control.as_mut_ptr().cast();
    msg.msg_controllen = space as _;

    unsafe {
        let cmsg = libc::CMSG_FIRSTHDR(&msg);
        (*cmsg).cmsg_level = libc::SOL_SOCKET;
        (*cmsg).cmsg_type = libc::SCM_RIGHTS;
        (*cmsg).cmsg_len = libc::CMSG_LEN(std::mem::size_of::<RawFd>() as u32) as _;
        std::ptr::write_unaligned(libc::CMSG_DATA(cmsg).cast::<RawFd>(), fd);
    }

    loop {
        stream.writable().await.unwrap();
        let sent = stream.try_io(tokio::io::Interest::WRITABLE, || {
            let n = unsafe { libc::sendmsg(stream.as_raw_fd(), &msg, 0) };
            if n < 0 {
                Err(std::io::Error::last_os_error())
            } else {
                Ok(n as usize)
            }
        });

        match sent {
            Ok(n) => {
                assert_eq!(n, bytes.len(), "a short write in a test");
                return;
            }
            Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => continue,
            Err(e) => panic!("sendmsg failed: {e}"),
        }
    }
}

fn connection_frame(client_port: &str) -> Vec<u8> {
    crate::frame::encode(&pb::Frame {
        id: 0,
        body: Some(pb::frame::Body::Connection(pb::Connection {
            client_ip: "localhost".to_string(),
            client_port: client_port.to_string(),
            tls_available: true,
            tls_required: false,
        })),
    })
}

/// A connected TCP pair on loopback: (the dialler's end, the agent's end).
async fn tcp_pair() -> (tokio::net::TcpStream, std::net::TcpStream) {
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let dialler = tokio::net::TcpStream::connect(listener.local_addr().unwrap())
        .await
        .unwrap();
    let (accepted, _) = listener.accept().unwrap();
    (dialler, accepted)
}

async fn expect_connection(events: &mut tokio::sync::mpsc::Receiver<Event>) -> PassedConnection {
    match next_event(events).await {
        Event::Connection(passed) => passed,
        other => panic!("expected a connection, got {other:?}"),
    }
}

async fn expect_protocol_error(events: &mut tokio::sync::mpsc::Receiver<Event>, what: &str) {
    match next_event(events).await {
        Event::Detached(DetachReason::Protocol(message)) => {
            assert!(message.contains(what), "unexpected reason: {message}")
        }
        other => panic!("expected a protocol error, got {other:?}"),
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn passes_connections_in_order() {
    let dir = tempfile::tempdir().unwrap();
    let path = socket_path(&dir);
    let listener = tokio::net::UnixListener::bind(&path).unwrap();

    let (_channel, mut events) = Channel::spawn(links_config(&path));
    let agent = answer_hello_expecting(&listener, welcome(), true).await;
    expect_attached(&mut events).await;

    let (mut first_dialler, first) = tcp_pair().await;
    let (mut second_dialler, second) = tcp_pair().await;
    first_dialler.write_all(b"first").await.unwrap();
    second_dialler.write_all(b"second").await.unwrap();

    // back to back, so the reader may see both in one read
    write_with_fd(&agent, &connection_frame("1"), first.as_raw_fd()).await;
    write_with_fd(&agent, &connection_frame("2"), second.as_raw_fd()).await;
    drop(first);
    drop(second);

    for (port, dialler, sent) in [
        ("1", &mut first_dialler, &b"first"[..]),
        ("2", &mut second_dialler, &b"second"[..]),
    ] {
        let mut passed = expect_connection(&mut events).await;
        assert_eq!(passed.client_ip, "localhost");
        assert_eq!(passed.client_port, port);
        assert!(passed.tls_available);
        assert!(!passed.tls_required);

        let mut got = vec![0u8; sent.len()];
        passed.stream.read_exact(&mut got).await.unwrap();
        assert_eq!(got, sent);

        passed.stream.write_all(b"reply").await.unwrap();
        let mut reply = [0u8; 5];
        dialler.read_exact(&mut reply).await.unwrap();
        assert_eq!(&reply, b"reply");
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn connection_without_descriptor_is_a_protocol_error() {
    let dir = tempfile::tempdir().unwrap();
    let path = socket_path(&dir);
    let listener = tokio::net::UnixListener::bind(&path).unwrap();

    let (_channel, mut events) = Channel::spawn(links_config(&path));
    let mut agent = answer_hello_expecting(&listener, welcome(), true).await;
    expect_attached(&mut events).await;

    agent.write_all(&connection_frame("1")).await.unwrap();
    expect_protocol_error(&mut events, "without a descriptor").await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn descriptor_no_connection_takes_is_a_protocol_error() {
    let dir = tempfile::tempdir().unwrap();
    let path = socket_path(&dir);
    let listener = tokio::net::UnixListener::bind(&path).unwrap();

    let (_channel, mut events) = Channel::spawn(links_config(&path));
    let agent = answer_hello_expecting(&listener, welcome(), true).await;
    expect_attached(&mut events).await;

    let (_dialler, accepted) = tcp_pair().await;
    let unsupported = crate::frame::encode(&pb::Frame {
        id: 0,
        body: Some(pb::frame::Body::Unsupported(pb::Unsupported {})),
    });
    write_with_fd(&agent, &unsupported, accepted.as_raw_fd()).await;
    expect_protocol_error(&mut events, "no connection frame takes").await;
}
