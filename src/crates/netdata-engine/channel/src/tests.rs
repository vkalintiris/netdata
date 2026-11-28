//! Tests against a small agent stand-in: a tokio `UnixListener` speaking the
//! same frames.

use std::path::{Path, PathBuf};
use std::time::Duration;

use prost::Message;
use tokio::io::{AsyncReadExt, AsyncWriteExt};

use crate::{Channel, Config, DetachReason, Event, Identity, RefusedReason, pb};

const WAIT: Duration = Duration::from_secs(10);

fn config(socket: &Path) -> Config {
    Config {
        socket: socket.to_path_buf(),
        name: "test".to_string(),
        accepts_links: false,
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
    let (mut stream, _) = listener.accept().await.unwrap();

    let hello = read_frame(&mut stream).await;
    let Some(pb::frame::Body::Hello(h)) = hello.body else {
        panic!("the first frame is not a hello: {hello:?}");
    };
    assert_eq!((h.version_min, h.version_max), (1, 1));
    assert_eq!(h.name, "test");
    assert!(!h.accepts_links);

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
