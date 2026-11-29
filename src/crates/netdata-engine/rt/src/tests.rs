//! Tests against an agent stand-in: a UNIX socket speaking the channel's
//! frames and a TCP listener whose connections it hands over. The stand-in,
//! and every far engine, run on a runtime of their own, so the test's
//! runtime counts only the node's tasks.

use std::net::SocketAddr;
use std::os::fd::{AsRawFd, RawFd};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use netdata_engine_channel::pb;
use netdata_engine_link::lab::LabService;
use prost::Message;
use tokio::io::{AsyncReadExt, AsyncWriteExt};

use crate::{Host, Node, NodeConfig, Stopped};

const WAIT: Duration = Duration::from_secs(5);
const KEY: &str = "11111111-2222-3333-4444-555555555555";
const NODE_GUID: &str = "00000000-0000-4000-8000-00000000c0de";
const OTHER_GUID: &str = "00000000-0000-4000-8000-0000000000ff";
const PARENT_GUID: &str = "00000000-0000-4000-8000-00000000fade";

fn guid(n: u32) -> String {
    format!("00000000-0000-4000-8000-{n:012x}")
}

// --------------------------------------------------------------------------------------------------------------------
// the agent stand-in

/// How the stand-in answers `ValidateStreamKey`.
#[derive(Clone, Copy)]
enum Verdict {
    Accept,
    Refuse,
    /// Closes the connection to the engine instead of answering.
    Close,
}

enum Command {
    Attach {
        machine_guid: String,
        certificate: Option<(PathBuf, PathBuf)>,
        done: tokio::sync::oneshot::Sender<()>,
    },
    Parents(pb::Parents),
    Nodes(pb::Nodes),
    Pass {
        tls_available: bool,
        tls_required: bool,
    },
    Verdict(Verdict),
    Detach,
}

/// One request the stand-in answered: (API key, machine GUID, client address).
type Asked = Arc<Mutex<Vec<(String, String, String)>>>;

struct StandIn {
    runtime: Option<tokio::runtime::Runtime>,
    commands: tokio::sync::mpsc::UnboundedSender<Command>,
    socket: PathBuf,
    tcp: SocketAddr,
    asked: Asked,
    _dir: tempfile::TempDir,
}

impl StandIn {
    fn start() -> StandIn {
        let runtime = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(2)
            .enable_all()
            .build()
            .unwrap();
        let dir = tempfile::tempdir().unwrap();
        let socket = dir.path().join("channel.sock");
        let asked = Asked::default();
        let (commands, receiver) = tokio::sync::mpsc::unbounded_channel();

        // The listeners belong to the stand-in's runtime; the test may run
        // inside another one, so this waits on a plain channel.
        let (bound_tx, bound) = std::sync::mpsc::channel();
        let (path, agent_asked) = (socket.clone(), asked.clone());
        runtime.spawn(async move {
            let unix = tokio::net::UnixListener::bind(&path).unwrap();
            let tcp = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
            bound_tx.send(tcp.local_addr().unwrap()).unwrap();
            agent(unix, tcp, receiver, agent_asked).await;
        });
        let addr = bound.recv_timeout(WAIT).unwrap();

        StandIn {
            runtime: Some(runtime),
            commands,
            socket,
            tcp: addr,
            asked,
            _dir: dir,
        }
    }

    fn handle(&self) -> tokio::runtime::Handle {
        self.runtime.as_ref().unwrap().handle().clone()
    }

    fn config(&self) -> NodeConfig {
        NodeConfig {
            socket: self.socket.clone(),
            name: "test".to_string(),
            manager: quick(),
        }
    }

    /// Accepts the node's next connection and welcomes it as `machine_guid`.
    async fn attach(&self, machine_guid: &str, certificate: Option<(&Path, &Path)>) {
        let (done, attached) = tokio::sync::oneshot::channel();
        let certificate = certificate.map(|(c, k)| (c.to_path_buf(), k.to_path_buf()));
        self.send(Command::Attach {
            machine_guid: machine_guid.to_string(),
            certificate,
            done,
        });
        tokio::time::timeout(WAIT, attached)
            .await
            .expect("the node did not attach")
            .unwrap();
    }

    fn send(&self, command: Command) {
        if self.commands.send(command).is_err() {
            panic!("the stand-in ended");
        }
    }

    /// Hands over the next TCP connection to its listener, then dials it with
    /// a link from `node` on the stand-in's runtime.
    async fn pass_and_dial(
        &self,
        tls_available: bool,
        tls_required: bool,
        node: &str,
        tls: netdata_engine_link::DialTls,
    ) -> Result<netdata_engine_link::Link, netdata_engine_link::DialError> {
        self.send(Command::Pass {
            tls_available,
            tls_required,
        });

        let (addr, node) = (self.tcp, local(node));
        let dial = self.handle().spawn(async move {
            let tcp = tokio::net::TcpStream::connect(addr).await.unwrap();
            netdata_engine_link::dial(
                tcp,
                tls,
                &node,
                &netdata_engine_link::ApiKey::new(KEY),
                LabService::new().services(),
                &netdata_engine_link::LinkConfig::default(),
            )
            .await
        });
        tokio::time::timeout(WAIT, dial)
            .await
            .expect("the dial did not end")
            .unwrap()
    }
}

impl Drop for StandIn {
    fn drop(&mut self) {
        if let Some(runtime) = self.runtime.take() {
            runtime.shutdown_background();
        }
    }
}

async fn read_frame(stream: &mut tokio::net::unix::OwnedReadHalf) -> std::io::Result<pb::Frame> {
    let mut len = [0u8; 4];
    stream.read_exact(&mut len).await?;

    let mut buf = vec![0u8; u32::from_be_bytes(len) as usize];
    stream.read_exact(&mut buf).await?;
    Ok(pb::Frame::decode(buf.as_slice()).unwrap())
}

fn encode(id: u64, body: pb::frame::Body) -> Vec<u8> {
    let frame = pb::Frame {
        id,
        body: Some(body),
    };
    let mut buf = (frame.encoded_len() as u32).to_be_bytes().to_vec();
    frame.encode(&mut buf).unwrap();
    buf
}

/// One `sendmsg` of `bytes` with `fd` attached to the first byte.
fn send_with_fd(socket: RawFd, bytes: &[u8], fd: RawFd) -> std::io::Result<usize> {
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

    let n = unsafe { libc::sendmsg(socket, &msg, 0) };
    if n < 0 {
        Err(std::io::Error::last_os_error())
    } else {
        Ok(n as usize)
    }
}

/// Writes `bytes` with `fd` attached to the first byte, as the agent does.
async fn write_with_fd(stream: &tokio::net::UnixStream, bytes: &[u8], fd: RawFd) {
    loop {
        stream.writable().await.unwrap();
        let sent = stream.try_io(tokio::io::Interest::WRITABLE, || {
            send_with_fd(stream.as_raw_fd(), bytes, fd)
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

/// The attached engine: frames it sends arrive through `frames`.
struct Engine {
    writer: tokio::net::unix::OwnedWriteHalf,
    reader: tokio::task::JoinHandle<()>,
}

impl Drop for Engine {
    fn drop(&mut self) {
        self.reader.abort();
    }
}

async fn agent(
    unix: tokio::net::UnixListener,
    tcp: tokio::net::TcpListener,
    mut commands: tokio::sync::mpsc::UnboundedReceiver<Command>,
    asked: Asked,
) {
    let (frames_tx, mut frames) = tokio::sync::mpsc::unbounded_channel::<pb::Frame>();
    let mut engine: Option<Engine> = None;
    let mut verdict = Verdict::Accept;

    loop {
        tokio::select! {
            command = commands.recv() => {
                let Some(command) = command else { return };
                match command {
                    Command::Attach { machine_guid, certificate, done } => {
                        let (stream, _) = unix.accept().await.unwrap();
                        let (mut reader, mut writer) = stream.into_split();

                        let hello = read_frame(&mut reader).await.unwrap();
                        let Some(pb::frame::Body::Hello(h)) = hello.body else {
                            panic!("the first frame is not a hello");
                        };
                        assert!(h.accepts_links);

                        let link_certificate = certificate.map(|(c, k)| pb::LinkCertificate {
                            certificate_path: c.display().to_string(),
                            key_path: k.display().to_string(),
                        });
                        let welcome = pb::frame::Body::Welcome(pb::Welcome {
                            version: 1,
                            identity: Some(pb::Identity {
                                machine_guid,
                                hostname: "stand-in".to_string(),
                                agent_version: "v0.0.0-test".to_string(),
                            }),
                            link_certificate,
                        });
                        writer.write_all(&encode(hello.id, welcome)).await.unwrap();

                        let frames_tx = frames_tx.clone();
                        let reader = tokio::spawn(async move {
                            while let Ok(frame) = read_frame(&mut reader).await {
                                if frames_tx.send(frame).is_err() {
                                    return;
                                }
                            }
                        });
                        engine = Some(Engine { writer, reader });
                        let _ = done.send(());
                    }
                    Command::Parents(parents) => {
                        let engine = engine.as_mut().expect("parents while detached");
                        let frame = encode(0, pb::frame::Body::Parents(parents));
                        engine.writer.write_all(&frame).await.unwrap();
                    }
                    Command::Nodes(nodes) => {
                        let engine = engine.as_mut().expect("nodes while detached");
                        let frame = encode(0, pb::frame::Body::Nodes(nodes));
                        engine.writer.write_all(&frame).await.unwrap();
                    }
                    Command::Pass { tls_available, tls_required } => {
                        let (connection, peer) = tcp.accept().await.unwrap();
                        let frame = encode(0, pb::frame::Body::Connection(pb::Connection {
                            client_ip: "localhost".to_string(),
                            client_port: peer.port().to_string(),
                            tls_available,
                            tls_required,
                        }));
                        let engine = engine.as_ref().expect("a connection while detached");
                        write_with_fd(engine.writer.as_ref(), &frame, connection.as_raw_fd()).await;
                    }
                    Command::Verdict(v) => verdict = v,
                    Command::Detach => engine = None,
                }
            }
            Some(frame) = frames.recv() => {
                let Some(pb::frame::Body::ValidateStreamKey(request)) = frame.body else {
                    panic!("unexpected frame from the engine: {frame:?}");
                };
                asked.lock().unwrap().push((
                    request.api_key,
                    request.machine_guid,
                    request.client_ip,
                ));

                let (accepted, reason) = match verdict {
                    Verdict::Accept => (true, String::new()),
                    Verdict::Refuse => (false, "the key is not enabled".to_string()),
                    Verdict::Close => {
                        engine = None;
                        continue;
                    }
                };
                let answer = pb::frame::Body::StreamKeyVerdict(pb::StreamKeyVerdict { accepted, reason });
                if let Some(engine) = engine.as_mut() {
                    engine.writer.write_all(&encode(frame.id, answer)).await.unwrap();
                }
            }
        }
    }
}

// --------------------------------------------------------------------------------------------------------------------
// helpers

fn quick() -> netdata_engine_link::ManagerConfig {
    netdata_engine_link::ManagerConfig {
        redial_min: Duration::from_millis(20),
        redial_max: Duration::from_millis(200),
        ..netdata_engine_link::ManagerConfig::default()
    }
}

fn local(machine_guid: &str) -> netdata_engine_link::LocalNode {
    netdata_engine_link::LocalNode {
        machine_guid: machine_guid.to_string(),
        hostname: format!("host-{}", &machine_guid[32..]),
    }
}

fn spawn_node(agent: &StandIn) -> Node {
    Node::spawn(agent.config(), LabService::new().services())
}

async fn manager_of(node: &Node) -> netdata_engine_link::Manager {
    tokio::time::timeout(WAIT, node.wait_manager())
        .await
        .expect("no manager in time")
        .expect("the node stopped")
}

/// Waits until the manager's links satisfy `what`.
async fn until(
    manager: &netdata_engine_link::Manager,
    what: impl Fn(&[netdata_engine_link::PeerLink]) -> bool,
) -> Vec<netdata_engine_link::PeerLink> {
    let mut changes = manager.changes();
    let deadline = tokio::time::Instant::now() + WAIT;

    loop {
        let links = manager.links();
        if what(&links) {
            return links;
        }
        let changed = tokio::time::timeout_at(deadline, changes.changed()).await;
        assert!(changed.is_ok(), "links not as expected in time: {links:?}");
    }
}

fn has(
    peer: &str,
    direction: netdata_engine_link::Direction,
) -> impl Fn(&[netdata_engine_link::PeerLink]) -> bool {
    move |links| {
        links
            .iter()
            .any(|l| l.peer.machine_guid == peer && l.direction == direction)
    }
}

async fn echo(
    channel: netdata_engine_link::LinkChannel,
) -> netdata_engine_link::lab::pb::EchoReply {
    let mut client = netdata_engine_link::lab::pb::lab_client::LabClient::new(channel);
    let request = netdata_engine_link::lab::pb::EchoRequest {
        payload: b"ping".to_vec().into(),
        delay_ms: 0,
    };
    client.echo(request).await.unwrap().into_inner()
}

/// Waits until no task is left on the test's runtime.
async fn no_task_left(within: Duration) {
    let metrics = tokio::runtime::Handle::current().metrics();
    let deadline = Instant::now() + within;

    while metrics.num_alive_tasks() > 0 {
        assert!(
            Instant::now() < deadline,
            "{} tasks are still alive",
            metrics.num_alive_tasks()
        );
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
}

/// A far engine that accepts links on its own listener, admitting everyone,
/// on the stand-in's runtime.
struct Acceptor {
    addr: SocketAddr,
    manager: netdata_engine_link::Manager,
    task: tokio::task::JoinHandle<()>,
}

impl Drop for Acceptor {
    fn drop(&mut self) {
        self.task.abort();
        self.manager.shutdown();
    }
}

struct AdmitAll;

impl netdata_engine_link::Admission for AdmitAll {
    async fn admit(
        &self,
        _: &str,
        _: &str,
        _: &netdata_engine_link::ApiKey,
        _: &str,
    ) -> Result<(), netdata_engine_link::Refusal> {
        Ok(())
    }
}

async fn acceptor(handle: &tokio::runtime::Handle, machine_guid: &str) -> Acceptor {
    let node = local(machine_guid);
    let started = handle.spawn(async move {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let router = std::sync::Arc::new(netdata_engine_link::NoRoutes);
        let manager =
            netdata_engine_link::Manager::new(node, LabService::new().services(), router, quick());

        let serving = manager.clone();
        let task = tokio::spawn(async move {
            let mut connections = tokio::task::JoinSet::new();
            loop {
                let (tcp, _) = listener.accept().await.unwrap();
                let manager = serving.clone();
                connections.spawn(async move {
                    let tls = netdata_engine_link::AcceptTls::None;
                    let _ = manager.accept(tcp, "localhost", tls, &AdmitAll).await;
                });
                while connections.try_join_next().is_some() {}
            }
        });
        (addr, manager, task)
    });

    let (addr, manager, task) = started.await.unwrap();
    Acceptor {
        addr,
        manager,
        task,
    }
}

fn parents_with(addr: SocketAddr, connected: bool) -> pb::Parents {
    pb::Parents {
        api_key: KEY.to_string(),
        parents: vec![pb::Parent {
            destination: addr.to_string(),
            tls: false,
            connected,
            address: if connected {
                addr.to_string()
            } else {
                String::new()
            },
            links: pb::parent::Links::Yes as i32,
            machine_guid: PARENT_GUID.to_string(),
        }],
        verify_certificate: true,
        verify_server_name: false,
        ca_file: String::new(),
        ca_path: String::new(),
    }
}

/// A self-signed certificate marked as an authority, as `openssl req -x509`
/// makes it, written as `cert.pem` and `key.pem` under `dir`.
fn write_certificate(dir: &Path) -> (PathBuf, PathBuf) {
    let names = vec!["localhost".to_string()];
    let mut params = rcgen::CertificateParams::new(names).unwrap();
    params.is_ca = rcgen::IsCa::Ca(rcgen::BasicConstraints::Unconstrained);
    let key = rcgen::KeyPair::generate().unwrap();
    let cert = params.self_signed(&key).unwrap();

    let (cert_path, key_path) = (dir.join("cert.pem"), dir.join("key.pem"));
    std::fs::write(&cert_path, cert.pem()).unwrap();
    std::fs::write(&key_path, key.serialize_pem()).unwrap();
    (cert_path, key_path)
}

fn dial_tls(ca_file: &Path) -> netdata_engine_link::DialTls {
    let policy = netdata_engine_link::TrustPolicy {
        verify_certificate: true,
        verify_server_name: false,
        ca_file: Some(ca_file.to_path_buf()),
        ca_path: None,
    };
    netdata_engine_link::DialTls::On {
        config: netdata_engine_link::client_config(&policy).unwrap(),
        server_name: rustls::pki_types::ServerName::try_from("localhost").unwrap(),
    }
}

// --------------------------------------------------------------------------------------------------------------------
// tests

// Admission's three outcomes: the agent accepts, refuses, or gives no answer.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn admission_asks_the_agent() {
    let agent = StandIn::start();
    let node = spawn_node(&agent);
    agent.attach(NODE_GUID, None).await;
    let manager = manager_of(&node).await;

    let off = netdata_engine_link::DialTls::Off;
    let link = agent
        .pass_and_dial(false, false, &guid(1), off.clone())
        .await;
    let link = link.expect("an accepted key admits");
    assert_eq!(link.peer().machine_guid, NODE_GUID);
    until(
        &manager,
        has(&guid(1), netdata_engine_link::Direction::Accepted),
    )
    .await;
    let reply = echo(link.channel()).await;
    assert_eq!(reply.caller.unwrap().machine_guid, guid(1));

    let asked = agent.asked.lock().unwrap().clone();
    let expected = vec![(KEY.to_string(), guid(1), "localhost".to_string())];
    assert_eq!(asked, expected);

    agent.send(Command::Verdict(Verdict::Refuse));
    let refused = agent
        .pass_and_dial(false, false, &guid(2), off.clone())
        .await;
    assert!(
        matches!(refused, Err(netdata_engine_link::DialError::NotAdmitted)),
        "{refused:?}"
    );

    agent.send(Command::Verdict(Verdict::Close));
    let unanswered = agent.pass_and_dial(false, false, &guid(3), off).await;
    assert!(
        matches!(unanswered, Err(netdata_engine_link::DialError::NotAdmitted)),
        "{unanswered:?}"
    );

    // the first link stays through all of it, and through the lost agent
    assert!(has(&guid(1), netdata_engine_link::Direction::Accepted)(
        &manager.links()
    ));
    assert_eq!(manager.links().len(), 1);
}

// The serving configuration is built when a connection first needs it, kept
// until the next attachment; a failure is not kept.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn serving_tls_is_built_on_first_need_and_a_failure_is_not_kept() {
    let agent = StandIn::start();
    let files = tempfile::tempdir().unwrap();
    let (cert, key) = (files.path().join("cert.pem"), files.path().join("key.pem"));

    // The files do not exist yet: attaching reads nothing.
    let node = spawn_node(&agent);
    agent.attach(NODE_GUID, Some((&cert, &key))).await;
    manager_of(&node).await;

    // TLS required but nothing loads: the connection is closed.
    let other = files.path().join("other");
    std::fs::create_dir(&other).unwrap();
    let (other_cert, _) = write_certificate(&other);
    let failed = agent
        .pass_and_dial(true, true, &guid(1), dial_tls(&other_cert))
        .await;
    assert!(failed.is_err());

    // The files appear: the next connection loads them.
    write_certificate(files.path());
    let link = agent
        .pass_and_dial(true, true, &guid(2), dial_tls(&cert))
        .await;
    link.expect("the configuration loads on the next connection");

    // Kept: the files are gone, TLS still works with the same certificate.
    let trusted = files.path().join("trusted.pem");
    std::fs::copy(&cert, &trusted).unwrap();
    std::fs::remove_file(&cert).unwrap();
    std::fs::remove_file(&key).unwrap();
    let kept = agent
        .pass_and_dial(true, true, &guid(3), dial_tls(&trusted))
        .await;
    kept.expect("the configuration is kept");
    let plain = agent
        .pass_and_dial(true, false, &guid(4), netdata_engine_link::DialTls::Off)
        .await;
    plain.expect("plaintext where TLS is only available");

    // A new attachment forgets it: TLS only available and nothing loads, so
    // the connection is served in plaintext.
    agent.send(Command::Detach);
    agent.attach(NODE_GUID, Some((&cert, &key))).await;
    let plain = agent
        .pass_and_dial(true, false, &guid(5), netdata_engine_link::DialTls::Off)
        .await;
    plain.expect("served as plaintext");
    write_certificate(&other);
    let tls = agent
        .pass_and_dial(true, false, &guid(6), dial_tls(&other.join("cert.pem")))
        .await;
    assert!(tls.is_err(), "TLS is refused without a configuration");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn another_machine_guid_stops_the_node() {
    let agent = StandIn::start();
    let node = spawn_node(&agent);
    agent.attach(NODE_GUID, None).await;
    manager_of(&node).await;

    // the same node again, with its GUID in upper case: nothing changes
    agent.send(Command::Detach);
    agent.attach(&NODE_GUID.to_uppercase(), None).await;
    tokio::time::sleep(Duration::from_millis(100)).await;
    assert!(node.manager().is_some());

    agent.send(Command::Detach);
    agent.attach(OTHER_GUID, None).await;

    let stopped = tokio::time::timeout(WAIT, node.stopped()).await.unwrap();
    let expected = Stopped::OtherNode {
        node: NODE_GUID.to_string(),
        reported: OTHER_GUID.to_string(),
    };
    assert_eq!(stopped, expected);
    assert!(node.manager().is_none());
}

// The node dials the connected parent and accepts a child; losing the agent
// leaves both links and the target alone.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn losing_the_agent_leaves_the_links_and_the_target() {
    let agent = StandIn::start();
    let parent = acceptor(&agent.handle(), PARENT_GUID).await;
    let node = spawn_node(&agent);
    agent.attach(NODE_GUID, None).await;
    let manager = manager_of(&node).await;
    assert_eq!(node.local(), Some(local_named(NODE_GUID, "stand-in")));

    agent.send(Command::Parents(parents_with(parent.addr, true)));
    until(
        &manager,
        has(PARENT_GUID, netdata_engine_link::Direction::Dialled),
    )
    .await;
    let off = netdata_engine_link::DialTls::Off;
    let child = agent
        .pass_and_dial(false, false, &guid(1), off)
        .await
        .unwrap();
    let before = until(&manager, |links| links.len() == 2).await;

    agent.send(Command::Detach);
    tokio::time::sleep(Duration::from_millis(300)).await;
    let mut after = manager.links();
    let mut before = before;
    before.sort_by(|a, b| a.peer.machine_guid.cmp(&b.peer.machine_guid));
    after.sort_by(|a, b| a.peer.machine_guid.cmp(&b.peer.machine_guid));
    assert_eq!(before, after);

    // calls work both ways while the agent is gone
    let channel = manager.channel(PARENT_GUID, WAIT).await.unwrap();
    assert_eq!(echo(channel).await.caller.unwrap().machine_guid, NODE_GUID);
    assert_eq!(
        echo(child.channel()).await.caller.unwrap().machine_guid,
        guid(1)
    );

    // the agent back, and its parent not connected yet: the target stays
    agent.attach(NODE_GUID, None).await;
    agent.send(Command::Parents(parents_with(parent.addr, false)));
    agent.send(Command::Parents(parents_with(parent.addr, true)));
    tokio::time::sleep(Duration::from_millis(300)).await;
    let mut now = manager.links();
    now.sort_by(|a, b| a.peer.machine_guid.cmp(&b.peer.machine_guid));
    assert_eq!(now, after);
    assert_eq!(parent.manager.links().len(), 1);
}

fn local_named(machine_guid: &str, hostname: &str) -> netdata_engine_link::LocalNode {
    netdata_engine_link::LocalNode {
        machine_guid: machine_guid.to_string(),
        hostname: hostname.to_string(),
    }
}

/// A node with a dialled link and an accepted one; the far ends run on the
/// stand-in's runtime.
async fn linked_node(agent: &StandIn, parent: &Acceptor) -> (Node, netdata_engine_link::Link) {
    let node = spawn_node(agent);
    agent.attach(NODE_GUID, None).await;
    let manager = manager_of(&node).await;

    agent.send(Command::Parents(parents_with(parent.addr, true)));
    let off = netdata_engine_link::DialTls::Off;
    let child = agent
        .pass_and_dial(false, false, &guid(1), off)
        .await
        .unwrap();
    until(&manager, |links| links.len() == 2).await;
    (node, child)
}

#[tokio::test]
async fn dropping_the_last_handle_leaves_no_task() {
    let agent = StandIn::start();
    let parent = acceptor(&agent.handle(), PARENT_GUID).await;
    let (node, child) = linked_node(&agent, &parent).await;

    let second = node.clone();
    drop(node);
    tokio::time::sleep(Duration::from_millis(50)).await;
    assert!(second.manager().is_some(), "a clone keeps the node");
    drop(second);

    // which reason the far end sees depends on timing
    let closed = tokio::time::timeout(WAIT, child.closed()).await;
    assert!(
        closed.is_ok(),
        "the far end of the accepted link is still open"
    );
    no_task_left(WAIT).await;
}

#[tokio::test]
async fn shutdown_leaves_no_task() {
    let agent = StandIn::start();
    let parent = acceptor(&agent.handle(), PARENT_GUID).await;
    let (node, child) = linked_node(&agent, &parent).await;

    node.shutdown();
    assert_eq!(
        tokio::time::timeout(WAIT, node.stopped()).await.unwrap(),
        Stopped::Shutdown
    );
    assert!(node.manager().is_none());
    // which reason the far end sees depends on timing
    let closed = tokio::time::timeout(WAIT, child.closed()).await;
    assert!(
        closed.is_ok(),
        "the far end of the accepted link is still open"
    );

    // the handle is still alive: shutdown alone ended every task
    no_task_left(WAIT).await;
    drop(node);
}

// --------------------------------------------------------------------------------------------------------------------
// the table of received hosts

fn present(machine_guid: &str, via: Option<&str>, hops: u32) -> pb::Node {
    pb::Node {
        machine_guid: machine_guid.to_string(),
        present: true,
        via: via.unwrap_or_default().to_string(),
        hops,
    }
}

fn gone(machine_guid: &str) -> pb::Node {
    pb::Node {
        machine_guid: machine_guid.to_string(),
        present: false,
        via: String::new(),
        hops: 0,
    }
}

fn host(machine_guid: &str, via: Option<&str>, hops: u32) -> Host {
    Host {
        machine_guid: machine_guid.to_string(),
        via: via.map(str::to_string),
        hops,
    }
}

fn sorted(mut hosts: Vec<Host>) -> Vec<Host> {
    hosts.sort_by(|a, b| a.machine_guid.cmp(&b.machine_guid));
    hosts
}

/// Returns once the node has handled every frame sent before: a connection
/// is handed over and admitted, which the events' task does in order.
async fn handled(agent: &StandIn, n: u32) {
    let off = netdata_engine_link::DialTls::Off;
    let link = agent.pass_and_dial(false, false, &guid(n), off).await;
    link.expect("the sync link is admitted");
}

/// What the node's router answers for `target`.
fn next_hop(node: &Node, target: &str) -> Option<String> {
    let router = crate::hosts::HostsRouter::new(node.handle.hosts.clone(), NODE_GUID);
    netdata_engine_link::Router::next_hop(&router, target)
}

// The whole set is built aside and replaces the table at its last frame;
// changes apply after it; a detach keeps the table, and the next set
// replaces it only when complete.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_table_is_replaced_by_each_whole_set() {
    let agent = StandIn::start();
    let node = spawn_node(&agent);
    agent.attach(NODE_GUID, None).await;
    manager_of(&node).await;

    let (a, b, c, d) = (guid(0xa), guid(0xb), guid(0xc), guid(0xd));
    let via = guid(0x100);

    agent.send(Command::Nodes(pb::Nodes {
        nodes: vec![present(&a, Some(&a), 1)],
        complete: false,
    }));
    handled(&agent, 1).await;
    assert_eq!(
        node.hosts(),
        vec![],
        "a set that is not complete is not used"
    );

    // in upper case from the agent, kept in lower case
    agent.send(Command::Nodes(pb::Nodes {
        nodes: vec![present(&b.to_uppercase(), Some(&via.to_uppercase()), 2)],
        complete: true,
    }));
    handled(&agent, 2).await;
    let first = sorted(vec![host(&a, Some(&a), 1), host(&b, Some(&via), 2)]);
    assert_eq!(node.hosts(), first);

    // changes after the set
    agent.send(Command::Nodes(pb::Nodes {
        nodes: vec![gone(&a), present(&c, None, 2), present(&b, Some(&b), 1)],
        complete: false,
    }));
    handled(&agent, 3).await;
    let changed = sorted(vec![host(&b, Some(&b), 1), host(&c, None, 2)]);
    assert_eq!(node.hosts(), changed);

    // the agent goes: the table stays
    agent.send(Command::Detach);
    tokio::time::sleep(Duration::from_millis(100)).await;
    assert_eq!(node.hosts(), changed);

    // back: the table stays until the new set is complete
    agent.attach(NODE_GUID, None).await;
    agent.send(Command::Nodes(pb::Nodes {
        nodes: vec![present(&d, Some(&d), 1)],
        complete: false,
    }));
    handled(&agent, 4).await;
    assert_eq!(node.hosts(), changed);

    // a set cut by a detach is dropped (d is not in the table at the end),
    // and the table stays
    agent.send(Command::Detach);
    agent.attach(NODE_GUID, None).await;
    agent.send(Command::Nodes(pb::Nodes {
        nodes: vec![],
        complete: false,
    }));
    handled(&agent, 5).await;
    assert_eq!(node.hosts(), changed);

    agent.send(Command::Nodes(pb::Nodes {
        nodes: vec![present(&a, Some(&via), 3)],
        complete: true,
    }));
    handled(&agent, 6).await;
    assert_eq!(node.hosts(), vec![host(&a, Some(&via), 3)]);

    // an agent that receives no host sends one empty frame with complete
    agent.send(Command::Detach);
    agent.attach(NODE_GUID, None).await;
    agent.send(Command::Nodes(pb::Nodes {
        nodes: vec![],
        complete: true,
    }));
    handled(&agent, 7).await;
    assert_eq!(node.hosts(), vec![]);
}

// The router names the next hop of a present host whose sender said who it
// is, and nothing for any other target; the manager lists the present hosts.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_router_answers_from_the_table() {
    let agent = StandIn::start();
    let node = spawn_node(&agent);
    agent.attach(NODE_GUID, None).await;
    let manager = manager_of(&node).await;

    let (direct, behind, unnamed, went) = (guid(0xa), guid(0xb), guid(0xc), guid(0xd));
    let via = guid(0x100);
    agent.send(Command::Nodes(pb::Nodes {
        nodes: vec![
            present(&direct, Some(&direct), 1),
            present(&behind, Some(&via), 2),
            present(&unnamed, None, 2),
            present(&went, Some(&via), 2),
            // the agent never sends its own host; the router ignores it anyway
            present(NODE_GUID, Some(&via), 2),
        ],
        complete: true,
    }));
    agent.send(Command::Nodes(pb::Nodes {
        nodes: vec![gone(&went)],
        complete: false,
    }));
    handled(&agent, 1).await;

    let answers = vec![
        next_hop(&node, &direct),
        next_hop(&node, &behind),
        next_hop(&node, &unnamed),
        next_hop(&node, &went),
        next_hop(&node, &guid(0xe)),
        next_hop(&node, NODE_GUID),
    ];
    let expected = vec![
        Some(direct.clone()),
        Some(via.clone()),
        None,
        None,
        None,
        None,
    ];
    assert_eq!(answers, expected);

    // The listing: every present host with its next hop, without this node.
    let below = |machine_guid: &str, next_hop: Option<&str>| netdata_engine_link::NodeBelow {
        machine_guid: machine_guid.to_owned(),
        next_hop: next_hop.map(str::to_owned),
    };
    let expected = vec![
        below(&direct, Some(&direct)),
        below(&behind, Some(&via)),
        below(&unnamed, None),
    ];
    assert_eq!(manager.below(), expected);
}

// The manager asks the node's table: a call that names a host behind a
// child goes on that child's link; any other target is unreachable here.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_manager_routes_with_the_table() {
    let agent = StandIn::start();
    let node = spawn_node(&agent);
    agent.attach(NODE_GUID, None).await;
    let manager = manager_of(&node).await;

    let child = guid(1);
    let (behind, unnamed) = (guid(0xb), guid(0xc));
    let off = netdata_engine_link::DialTls::Off;
    let link = agent
        .pass_and_dial(false, false, &child, off)
        .await
        .unwrap();

    agent.send(Command::Nodes(pb::Nodes {
        nodes: vec![
            present(&child, Some(&child), 1),
            present(&behind, Some(&child), 2),
            present(&unnamed, None, 2),
        ],
        complete: true,
    }));
    handled(&agent, 2).await;

    let routed = manager.channel(&behind, Duration::ZERO).await;
    assert!(routed.is_ok(), "a host behind the child goes on its link");
    for target in [unnamed.clone(), guid(0xe), NODE_GUID.to_string()] {
        let channel = manager.channel(&target, Duration::ZERO).await;
        assert!(
            matches!(channel, Err(netdata_engine_link::CallError::Unreachable)),
            "{target}: {channel:?}"
        );
    }

    // the host goes: unreachable again, while the child's link stays
    agent.send(Command::Nodes(pb::Nodes {
        nodes: vec![gone(&behind)],
        complete: false,
    }));
    handled(&agent, 3).await;
    let channel = manager.channel(&behind, Duration::ZERO).await;
    assert!(
        matches!(channel, Err(netdata_engine_link::CallError::Unreachable)),
        "{channel:?}"
    );
    assert_eq!(
        echo(link.channel()).await.caller.unwrap().machine_guid,
        child
    );
}

// --------------------------------------------------------------------------------------------------------------------
// the log of a node that cannot attach

/// The level and the message of every event of this crate, logged on the
/// thread of the test while the capture was its default.
#[derive(Clone, Default)]
struct Capture {
    lines: Arc<Mutex<Vec<(tracing::Level, String)>>>,
}

impl Capture {
    fn not_attached(&self) -> Vec<(tracing::Level, String)> {
        let mut found = Vec::new();
        for (level, message) in self.lines.lock().unwrap().iter() {
            if message.starts_with("not attached to the agent") {
                found.push((*level, message.clone()));
            }
        }
        found
    }
}

struct MessageText(String);

impl tracing::field::Visit for MessageText {
    fn record_debug(&mut self, field: &tracing::field::Field, value: &dyn std::fmt::Debug) {
        if field.name() == "message" {
            self.0 = format!("{value:?}");
        }
    }
}

impl tracing::Subscriber for Capture {
    fn enabled(&self, _: &tracing::Metadata<'_>) -> bool {
        true
    }

    fn max_level_hint(&self) -> Option<tracing::level_filters::LevelFilter> {
        Some(tracing::level_filters::LevelFilter::TRACE)
    }

    fn new_span(&self, _: &tracing::span::Attributes<'_>) -> tracing::span::Id {
        tracing::span::Id::from_u64(1)
    }

    fn record(&self, _: &tracing::span::Id, _: &tracing::span::Record<'_>) {}

    fn record_follows_from(&self, _: &tracing::span::Id, _: &tracing::span::Id) {}

    fn event(&self, event: &tracing::Event<'_>) {
        if !event.metadata().target().starts_with("netdata_engine_rt") {
            return;
        }
        let mut message = MessageText(String::new());
        event.record(&mut message);
        let level = *event.metadata().level();
        self.lines.lock().unwrap().push((level, message.0));
    }

    fn enter(&self, _: &tracing::span::Id) {}

    fn exit(&self, _: &tracing::span::Id) {}
}

// The capture is the default of this thread only. The runtime of the test
// has one thread, so the node's and the channel's tasks run, and log, here.
#[tokio::test]
async fn a_node_that_cannot_attach_says_why_once() {
    let flavor = tokio::runtime::Handle::current().runtime_flavor();
    assert_eq!(flavor, tokio::runtime::RuntimeFlavor::CurrentThread);
    let capture = Capture::default();
    let _guard = tracing::subscriber::set_default(capture.clone());

    let dir = tempfile::tempdir().unwrap();
    let config = NodeConfig {
        socket: dir.path().join("no-agent.sock"),
        name: "test".to_string(),
        manager: quick(),
    };
    let node = Node::spawn(config, netdata_engine_link::Services::new());

    // the channel tries again after 0.1 s, 0.2 s and 0.4 s
    let deadline = Instant::now() + WAIT;
    while capture.not_attached().len() < 4 {
        assert!(Instant::now() < deadline, "{:?}", capture.not_attached());
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    drop(node);

    let lines = capture.not_attached();
    let reason = "not attached to the agent: the agent's socket was not found";
    assert_eq!(
        lines[0],
        (tracing::Level::INFO, format!("{reason}; trying again"))
    );
    for line in &lines[1..] {
        assert_eq!(line, &(tracing::Level::DEBUG, reason.to_string()));
    }
}
