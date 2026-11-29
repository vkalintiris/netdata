//! An engine at its limit of open files loses the connection the agent passes
//! and stays attached.
//!
//! The only test of this binary: it lowers the limit of open files of its
//! process, which cargo runs apart from the other test binaries, so no other
//! test runs with that limit.
//!
//! It runs on Linux and on macOS: what a kernel does with a descriptor that
//! does not fit differs between systems, and the engine must stay attached on
//! both.

#![cfg(any(target_os = "linux", target_os = "macos"))]

use std::os::fd::{AsFd, AsRawFd, OwnedFd, RawFd};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use netdata_engine_channel::{Channel, Config, Event, pb};
use prost::Message;
use tokio::io::{AsyncReadExt, AsyncWriteExt};

const WAIT: Duration = Duration::from_secs(10);

/// One captured event: level and message, and the other fields as text.
#[derive(Debug, Clone)]
struct Line {
    level: tracing::Level,
    target: String,
    message: String,
    fields: Vec<(String, String)>,
}

#[derive(Clone, Default)]
struct Capture {
    lines: Arc<Mutex<Vec<Line>>>,
}

impl Capture {
    fn of_channel(&self, level: tracing::Level, message_start: &str) -> Vec<Line> {
        let mut found = Vec::new();
        for line in self.lines.lock().unwrap().iter() {
            if line.target.starts_with("netdata_engine_channel")
                && line.level == level
                && line.message.starts_with(message_start)
            {
                found.push(line.clone());
            }
        }
        found
    }

    async fn wait_for(&self, level: tracing::Level, message_start: &str) {
        let deadline = tokio::time::Instant::now() + WAIT;
        while self.of_channel(level, message_start).is_empty() {
            assert!(
                tokio::time::Instant::now() < deadline,
                "no {level} line \"{message_start}\" in time"
            );
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    }
}

#[derive(Default)]
struct Fields {
    message: String,
    fields: Vec<(String, String)>,
}

impl tracing::field::Visit for Fields {
    fn record_debug(&mut self, field: &tracing::field::Field, value: &dyn std::fmt::Debug) {
        match field.name() {
            "message" => self.message = format!("{value:?}"),
            name => self.fields.push((name.to_string(), format!("{value:?}"))),
        }
    }
}

impl tracing::Subscriber for Capture {
    fn enabled(&self, _: &tracing::Metadata<'_>) -> bool {
        true
    }

    fn new_span(&self, _: &tracing::span::Attributes<'_>) -> tracing::span::Id {
        tracing::span::Id::from_u64(1)
    }

    fn record(&self, _: &tracing::span::Id, _: &tracing::span::Record<'_>) {}

    fn record_follows_from(&self, _: &tracing::span::Id, _: &tracing::span::Id) {}

    fn event(&self, event: &tracing::Event<'_>) {
        let mut fields = Fields::default();
        event.record(&mut fields);

        self.lines.lock().unwrap().push(Line {
            level: *event.metadata().level(),
            target: event.metadata().target().to_string(),
            message: fields.message,
            fields: fields.fields,
        });
    }

    fn enter(&self, _: &tracing::span::Id) {}

    fn exit(&self, _: &tracing::span::Id) {}
}

fn encode(frame: &pb::Frame) -> Vec<u8> {
    let mut buf = (frame.encoded_len() as u32).to_be_bytes().to_vec();
    frame.encode(&mut buf).unwrap();
    buf
}

async fn read_frame(stream: &mut tokio::net::UnixStream) -> pb::Frame {
    let mut len = [0u8; 4];
    stream.read_exact(&mut len).await.unwrap();

    let mut buf = vec![0u8; u32::from_be_bytes(len) as usize];
    stream.read_exact(&mut buf).await.unwrap();
    pb::Frame::decode(buf.as_slice()).unwrap()
}

fn connection_frame(client_port: &str) -> Vec<u8> {
    encode(&pb::Frame {
        id: 0,
        body: Some(pb::frame::Body::Connection(pb::Connection {
            client_ip: "127.0.0.1".to_string(),
            client_port: client_port.to_string(),
            tls_available: false,
            tls_required: false,
        })),
    })
}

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

/// A connected TCP pair on loopback: (the dialler's end, the agent's end).
async fn tcp_pair() -> (tokio::net::TcpStream, std::net::TcpStream) {
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let dialler = tokio::net::TcpStream::connect(listener.local_addr().unwrap())
        .await
        .unwrap();
    let (accepted, _) = listener.accept().unwrap();
    (dialler, accepted)
}

/// The highest descriptor number open in this process.
fn highest_fd() -> i32 {
    let mut highest = 0;
    // On Linux and on macOS, the descriptors of the process that reads it.
    for entry in std::fs::read_dir("/dev/fd").unwrap() {
        let name = entry.unwrap().file_name();
        if let Ok(fd) = name.to_string_lossy().parse::<i32>() {
            highest = highest.max(fd);
        }
    }
    highest
}

fn set_soft_limit(soft: libc::rlim_t) {
    let mut limit = libc::rlimit {
        rlim_cur: 0,
        rlim_max: 0,
    };
    assert_eq!(
        unsafe { libc::getrlimit(libc::RLIMIT_NOFILE, &mut limit) },
        0
    );

    limit.rlim_cur = soft;
    assert_eq!(unsafe { libc::setrlimit(libc::RLIMIT_NOFILE, &limit) }, 0);
}

/// Takes every free descriptor of this process with copies of `of`.
fn fill_descriptors(of: &std::fs::File) -> Vec<OwnedFd> {
    let mut fillers = Vec::new();
    loop {
        match of.as_fd().try_clone_to_owned() {
            Ok(fd) => fillers.push(fd),
            Err(e) => {
                assert_eq!(e.raw_os_error(), Some(libc::EMFILE), "{e}");
                return fillers;
            }
        }
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_connection_passed_at_the_limit_is_lost_and_the_engine_stays_attached() {
    let capture = Capture::default();
    tracing::subscriber::set_global_default(capture.clone()).unwrap();

    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("channel.sock");
    let listener = tokio::net::UnixListener::bind(&path).unwrap();

    let (channel, mut events) = Channel::spawn(Config {
        socket: path.clone(),
        name: "test".to_string(),
        accepts_links: true,
    });

    let (mut agent, _) = listener.accept().await.unwrap();
    let hello = read_frame(&mut agent).await;
    assert!(matches!(hello.body, Some(pb::frame::Body::Hello(_))));
    let welcome = pb::Frame {
        id: hello.id,
        body: Some(pb::frame::Body::Welcome(pb::Welcome {
            version: 1,
            identity: Some(pb::Identity::default()),
            link_certificate: None,
        })),
    };
    agent.write_all(&encode(&welcome)).await.unwrap();

    match tokio::time::timeout(WAIT, events.recv()).await.unwrap() {
        Some(Event::Attached(_)) => {}
        other => panic!("expected attached, got {other:?}"),
    }

    // every descriptor the rest of the test needs, before the process is full
    let (mut lost_dialler, lost) = tcp_pair().await;
    let (mut taken_dialler, taken) = tcp_pair().await;

    let null = std::fs::File::open("/dev/null").unwrap();

    let soft = highest_fd() as libc::rlim_t + 64;
    set_soft_limit(soft);
    let mut fillers = fill_descriptors(&null);
    assert!(!fillers.is_empty());

    write_with_fd(&agent, &connection_frame("1"), lost.as_raw_fd()).await;
    capture
        .wait_for(tracing::Level::WARN, "link connection lost")
        .await;

    // the agent's copy closes; the copy in flight was dropped by the kernel
    drop(lost);
    let mut buf = [0u8; 1];
    let n = tokio::time::timeout(WAIT, lost_dialler.read(&mut buf))
        .await
        .expect("the lost connection did not close in time")
        .unwrap();
    assert_eq!(n, 0, "the lost connection is closed");

    fillers.truncate(fillers.len() - 8);

    taken_dialler.write_all(b"opening").await.unwrap();
    write_with_fd(&agent, &connection_frame("2"), taken.as_raw_fd()).await;
    drop(taken);

    // the next event after the lost connection: no detach came before it
    let mut passed = match tokio::time::timeout(WAIT, events.recv()).await.unwrap() {
        Some(Event::Connection(passed)) => passed,
        other => panic!("expected the next connection, got {other:?}"),
    };
    assert_eq!(passed.client_port, "2");

    let mut opening = [0u8; 7];
    passed.stream.read_exact(&mut opening).await.unwrap();
    assert_eq!(&opening, b"opening");
    passed.stream.write_all(b"answer").await.unwrap();
    let mut answer = [0u8; 6];
    taken_dialler.read_exact(&mut answer).await.unwrap();
    assert_eq!(&answer, b"answer");

    assert!(channel.identity().is_some(), "still attached");
    assert!(events.try_recv().is_err(), "no other event");

    let warnings = capture.of_channel(tracing::Level::WARN, "link connection lost");
    assert_eq!(warnings.len(), 1, "{warnings:?}");
    let fields = &warnings[0].fields;
    let soft = soft.to_string();
    for (name, value) in [
        ("client_ip", "127.0.0.1"),
        ("client_port", "1"),
        ("open_files_limit", soft.as_str()),
    ] {
        assert!(
            fields.iter().any(|(n, v)| n == name && v == value),
            "{name} is not {value}: {fields:?}"
        );
    }

    let infos = capture.of_channel(
        tracing::Level::INFO,
        "link connection taken after lost connections",
    );
    assert_eq!(infos.len(), 1, "{infos:?}");
    assert!(
        infos[0].fields.iter().any(|(n, v)| n == "lost" && v == "1"),
        "{infos:?}"
    );

    drop(fillers);
}
