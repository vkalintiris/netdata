//! Tests against a small agent stand-in: a tokio `UnixListener` speaking the
//! same frames.

use std::os::fd::{AsRawFd, RawFd};
use std::path::{Path, PathBuf};
use std::time::Duration;

use prost::Message;
use tokio::io::{AsyncReadExt, AsyncWriteExt};

use crate::{
    ApiKey, Channel, Config, DetachReason, Event, Identity, KeyVerdict, LinkCertificate, Links,
    NodeChange, NodeState, Nodes, Parent, Parents, PassedConnection, RefusedReason, RequestError,
    pb,
};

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
        link_certificate: None,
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
        link_certificate: None,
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

// --------------------------------------------------------------------------------------------------------------------
// parents, certificates and stream keys

const KEY: &str = "00000000-1111-2222-3333-444444444444";

#[test]
fn api_key_is_never_printed() {
    let key = ApiKey::new(KEY);
    assert!(!format!("{key:?}").contains(KEY));
    assert!(!format!("{key}").contains(KEY));

    let parents = Parents {
        api_key: Some(key.clone()),
        parents: Vec::new(),
        verify_certificate: true,
        verify_server_name: false,
        ca_file: None,
        ca_path: None,
    };
    assert!(!format!("{parents:?}").contains(KEY));
    assert_eq!(key.expose(), KEY);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn welcome_carries_the_link_certificate() {
    let dir = tempfile::tempdir().unwrap();
    let path = socket_path(&dir);
    let listener = tokio::net::UnixListener::bind(&path).unwrap();

    let (channel, mut events) = Channel::spawn(config(&path));

    let mut body = welcome();
    if let pb::frame::Body::Welcome(w) = &mut body {
        w.link_certificate = Some(pb::LinkCertificate {
            certificate_path: "/etc/netdata/ssl/cert.pem".to_string(),
            key_path: "/etc/netdata/ssl/key.pem".to_string(),
        });
    }
    let _stream = answer_hello(&listener, body).await;

    let expected = Identity {
        link_certificate: Some(LinkCertificate {
            certificate: PathBuf::from("/etc/netdata/ssl/cert.pem"),
            key: PathBuf::from("/etc/netdata/ssl/key.pem"),
        }),
        ..identity()
    };
    match next_event(&mut events).await {
        Event::Attached(id) => assert_eq!(id, expected),
        other => panic!("expected attached, got {other:?}"),
    }
    assert_eq!(channel.identity(), Some(expected));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn parents_arrive_as_events() {
    let dir = tempfile::tempdir().unwrap();
    let path = socket_path(&dir);
    let listener = tokio::net::UnixListener::bind(&path).unwrap();

    let (_channel, mut events) = Channel::spawn(config(&path));
    let mut agent = answer_hello(&listener, welcome()).await;
    expect_attached(&mut events).await;

    let parents = |connected: bool| pb::Parents {
        api_key: KEY.to_string(),
        parents: vec![
            pb::Parent {
                destination: "parent.example:19999".to_string(),
                tls: true,
                connected,
                address: if connected {
                    "192.0.2.1:19999".to_string()
                } else {
                    String::new()
                },
                links: pb::parent::Links::Yes as i32,
                machine_guid: "66666666-7777-8888-9999-000000000000".to_string(),
            },
            pb::Parent {
                destination: "other.example".to_string(),
                ..Default::default()
            },
        ],
        verify_certificate: true,
        verify_server_name: false,
        ca_file: "/etc/ssl/ca.pem".to_string(),
        ca_path: String::new(),
    };

    for connected in [true, false] {
        write_frame(
            &mut agent,
            pb::Frame {
                id: 0,
                body: Some(pb::frame::Body::Parents(parents(connected))),
            },
        )
        .await;

        let expected = Parents {
            api_key: Some(ApiKey::new(KEY)),
            parents: vec![
                Parent {
                    destination: "parent.example:19999".to_string(),
                    tls: true,
                    connected,
                    address: connected.then(|| "192.0.2.1:19999".to_string()),
                    links: Links::Yes,
                    machine_guid: Some("66666666-7777-8888-9999-000000000000".to_string()),
                },
                Parent {
                    destination: "other.example".to_string(),
                    tls: false,
                    connected: false,
                    address: None,
                    links: Links::Unknown,
                    machine_guid: None,
                },
            ],
            verify_certificate: true,
            verify_server_name: false,
            ca_file: Some(PathBuf::from("/etc/ssl/ca.pem")),
            ca_path: None,
        };

        match next_event(&mut events).await {
            Event::Parents(got) => assert_eq!(got, expected),
            other => panic!("expected parents, got {other:?}"),
        }
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn nodes_arrive_as_events() {
    let dir = tempfile::tempdir().unwrap();
    let path = socket_path(&dir);
    let listener = tokio::net::UnixListener::bind(&path).unwrap();

    let (_channel, mut events) = Channel::spawn(config(&path));
    let mut agent = answer_hello(&listener, welcome()).await;
    expect_attached(&mut events).await;

    let child = "11111111-2222-4333-8444-555555555555";
    let grandchild = "66666666-7777-4888-8999-000000000000";
    let unknown = "aaaaaaaa-bbbb-4ccc-8ddd-eeeeeeeeeeee";

    let frames = [
        pb::Nodes {
            nodes: vec![
                pb::Node {
                    machine_guid: child.to_string(),
                    present: true,
                    via: child.to_string(),
                    hops: 1,
                },
                pb::Node {
                    machine_guid: grandchild.to_string(),
                    present: true,
                    via: child.to_string(),
                    hops: 2,
                },
            ],
            complete: false,
        },
        pb::Nodes {
            nodes: vec![pb::Node {
                machine_guid: unknown.to_string(),
                present: true,
                via: String::new(),
                hops: 3,
            }],
            complete: true,
        },
        pb::Nodes {
            nodes: vec![pb::Node {
                machine_guid: grandchild.to_string(),
                present: false,
                via: String::new(),
                hops: 0,
            }],
            complete: false,
        },
    ];

    let expected = [
        Nodes {
            changes: vec![
                NodeChange {
                    machine_guid: child.to_string(),
                    state: NodeState::Present {
                        via: Some(child.to_string()),
                        hops: 1,
                    },
                },
                NodeChange {
                    machine_guid: grandchild.to_string(),
                    state: NodeState::Present {
                        via: Some(child.to_string()),
                        hops: 2,
                    },
                },
            ],
            complete: false,
        },
        Nodes {
            changes: vec![NodeChange {
                machine_guid: unknown.to_string(),
                state: NodeState::Present { via: None, hops: 3 },
            }],
            complete: true,
        },
        Nodes {
            changes: vec![NodeChange {
                machine_guid: grandchild.to_string(),
                state: NodeState::Gone,
            }],
            complete: false,
        },
    ];

    for (frame, expected) in frames.into_iter().zip(expected) {
        write_frame(
            &mut agent,
            pb::Frame {
                id: 0,
                body: Some(pb::frame::Body::Nodes(frame)),
            },
        )
        .await;

        match next_event(&mut events).await {
            Event::Nodes(got) => assert_eq!(got, expected),
            other => panic!("expected nodes, got {other:?}"),
        }
    }
}

/// Reads one ValidateStreamKey from the stand-in's side and returns its id.
async fn expect_validate(agent: &mut tokio::net::UnixStream) -> (u64, pb::ValidateStreamKey) {
    let frame = read_frame(agent).await;
    match frame.body {
        Some(pb::frame::Body::ValidateStreamKey(v)) => (frame.id, v),
        _ => panic!("expected a ValidateStreamKey (id {})", frame.id),
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn validate_stream_key_round_trips() {
    let dir = tempfile::tempdir().unwrap();
    let path = socket_path(&dir);
    let listener = tokio::net::UnixListener::bind(&path).unwrap();

    let (channel, mut events) = Channel::spawn(config(&path));
    let mut agent = answer_hello(&listener, welcome()).await;
    expect_attached(&mut events).await;

    let key = ApiKey::new(KEY);
    let asking = tokio::spawn({
        let channel = channel.clone();
        let key = key.clone();
        async move {
            let first = channel
                .validate_stream_key(&key, "guid-1", "localhost")
                .await;
            let second = channel
                .validate_stream_key(&key, "guid-2", "192.0.2.7")
                .await;
            (first, second)
        }
    });

    let (id1, v1) = expect_validate(&mut agent).await;
    assert_eq!(
        (
            v1.api_key.as_str(),
            v1.machine_guid.as_str(),
            v1.client_ip.as_str()
        ),
        (KEY, "guid-1", "localhost")
    );
    write_frame(
        &mut agent,
        pb::Frame {
            id: id1,
            body: Some(pb::frame::Body::StreamKeyVerdict(pb::StreamKeyVerdict {
                accepted: true,
                reason: String::new(),
            })),
        },
    )
    .await;

    let (id2, v2) = expect_validate(&mut agent).await;
    assert_ne!(id1, id2);
    assert_eq!(
        (v2.machine_guid.as_str(), v2.client_ip.as_str()),
        ("guid-2", "192.0.2.7")
    );
    write_frame(
        &mut agent,
        pb::Frame {
            id: id2,
            body: Some(pb::frame::Body::StreamKeyVerdict(pb::StreamKeyVerdict {
                accepted: false,
                reason: "denied".to_string(),
            })),
        },
    )
    .await;

    let (first, second) = tokio::time::timeout(WAIT, asking).await.unwrap().unwrap();
    assert_eq!(first.unwrap(), KeyVerdict::Accepted);
    assert_eq!(
        second.unwrap(),
        KeyVerdict::Refused {
            reason: "denied".to_string()
        }
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn validate_stream_key_fails_at_once_while_detached() {
    let dir = tempfile::tempdir().unwrap();
    let path = socket_path(&dir);

    let (channel, _events) = Channel::spawn(config(&path));

    let started = std::time::Instant::now();
    let result = channel
        .validate_stream_key(&ApiKey::new(KEY), "guid", "localhost")
        .await;
    assert!(matches!(result, Err(RequestError::Detached)), "{result:?}");
    assert!(started.elapsed() < Duration::from_secs(1));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn validate_stream_key_unsupported_lost_and_timeout() {
    let dir = tempfile::tempdir().unwrap();
    let path = socket_path(&dir);
    let listener = tokio::net::UnixListener::bind(&path).unwrap();

    let (channel, mut events) = Channel::spawn(config(&path));
    let mut agent = answer_hello(&listener, welcome()).await;
    expect_attached(&mut events).await;
    let key = ApiKey::new(KEY);

    // an agent without the request answers Unsupported
    let asking = tokio::spawn({
        let (channel, key) = (channel.clone(), key.clone());
        async move { channel.validate_stream_key(&key, "guid", "localhost").await }
    });
    let (id, _) = expect_validate(&mut agent).await;
    write_frame(
        &mut agent,
        pb::Frame {
            id,
            body: Some(pb::frame::Body::Unsupported(pb::Unsupported {})),
        },
    )
    .await;
    let result = tokio::time::timeout(WAIT, asking).await.unwrap().unwrap();
    assert!(
        matches!(result, Err(RequestError::Unsupported)),
        "{result:?}"
    );

    // no answer
    let started = std::time::Instant::now();
    let asking = tokio::spawn({
        let (channel, key) = (channel.clone(), key.clone());
        async move { channel.validate_stream_key(&key, "guid", "localhost").await }
    });
    let _ = expect_validate(&mut agent).await;
    let result = tokio::time::timeout(WAIT, asking).await.unwrap().unwrap();
    assert!(
        matches!(result, Err(RequestError::Timeout(_))),
        "{result:?}"
    );
    assert!(started.elapsed() >= crate::REQUEST_TIMEOUT);

    // the agent goes away while a request waits
    let asking = tokio::spawn({
        let (channel, key) = (channel.clone(), key.clone());
        async move { channel.validate_stream_key(&key, "guid", "localhost").await }
    });
    let _ = expect_validate(&mut agent).await;
    drop(agent);
    let result = tokio::time::timeout(WAIT, asking).await.unwrap().unwrap();
    assert!(matches!(result, Err(RequestError::Lost)), "{result:?}");
}
