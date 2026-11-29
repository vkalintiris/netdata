//! Development tool for the engine channel and links: attaches to a running
//! agent, runs the channel's conformance checks against it, or runs as an
//! engine for the link checks. Never packaged.

use std::io::{Read, Write};
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use netdata_engine_channel::pb;
use prost::Message;

mod censuscheck;
mod engine;
mod linkcheck;
mod load;
mod movecheck;
mod netcheck;
mod nodes;
mod parents;
mod routecheck;

const READ_TIMEOUT: Duration = Duration::from_secs(2);
const RETRY_FOR: Duration = Duration::from_secs(2);
const MAX_FRAME: usize = 1024 * 1024;
const MAX_ENGINES: usize = 8;

pub(crate) type Check<'a> = (&'static str, Box<dyn Fn() -> Result<(), String> + 'a>);

#[derive(clap::Parser)]
#[command(about = "Exercise the engine channel of a running Netdata Agent")]
struct Cli {
    #[command(subcommand)]
    command: Command,
}

#[derive(clap::Args)]
#[group(required = true, multiple = false)]
pub(crate) struct Target {
    /// The agent's channel socket.
    #[arg(long)]
    socket: Option<PathBuf>,
    /// The agent's run directory; the socket is <dir>/engine/channel.sock.
    #[arg(long)]
    run_dir: Option<PathBuf>,
}

impl Target {
    pub(crate) fn socket(&self) -> PathBuf {
        match (&self.socket, &self.run_dir) {
            (Some(socket), _) => socket.clone(),
            (None, Some(dir)) => dir.join("engine").join("channel.sock"),
            (None, None) => unreachable!("clap requires one of them"),
        }
    }
}

#[derive(clap::Subcommand)]
enum Command {
    /// Attach without accepting links, print the identity and every event until interrupted.
    Attach {
        #[command(flatten)]
        target: Target,
    },
    /// Run the conformance checks and print one PASS or FAIL line per check.
    Check {
        #[command(flatten)]
        target: Target,
        /// The machine GUID the agent must report.
        #[arg(long)]
        expect_guid: Option<String>,
        #[command(flatten)]
        links: LinkArgs,
        #[command(flatten)]
        parents: Box<parents::ParentArgs>,
        #[command(flatten)]
        nodes: nodes::NodeArgs,
    },
    /// Check 19 (parents-follow): waits until the child streams to its parent, then
    /// until it does not after the parent's port refuses connections, then until it
    /// streams again. Restart the parent meanwhile.
    Follow {
        #[command(flatten)]
        args: parents::FollowArgs,
    },
    /// Check 27 (nodes-pages): opens many STREAM requests, checks the whole set an
    /// attaching engine gets, closes them and waits until every one is gone.
    NodesPages {
        #[command(flatten)]
        args: nodes::PagesArgs,
    },
    /// Check 28 (nodes-follow): waits until the child's host (and the grandchild's)
    /// go from the parent and come back with the same next hops. Restart the child meanwhile.
    NodesFollow {
        #[command(flatten)]
        args: nodes::FollowArgs,
    },
    /// Run as an engine: a node with the lab service, the census and a control socket, until
    /// SIGTERM.
    Engine {
        #[command(flatten)]
        args: engine::EngineArgs,
    },
    /// Send one request to an engine's control socket and print the answer.
    Control {
        #[command(flatten)]
        args: engine::ControlArgs,
    },
    /// Dial a link by hand with a chosen identity, key and trust; print what it ended with.
    Dial {
        #[command(flatten)]
        args: linkcheck::DialArgs,
    },
    /// Checks 30 to 35 on a parent's engine and a child's engine, linked.
    LinkCheck {
        #[command(flatten)]
        args: Box<linkcheck::LinkCheckArgs>,
    },
    /// Wait for the engines' link: at start (link-up), after the parent's engine restarted
    /// (36, engine-restart), or around a restart of the parent agent (37, agent-restart).
    Relink {
        #[command(flatten)]
        args: Box<linkcheck::RelinkArgs>,
    },
    /// Checks 38 to 42 on the engines of a parent, a child and a grandchild: calls
    /// passed down, a stream, unreachable nodes, links by hand to the child's agent.
    /// Check 40 prints "stop the child's engine now" and "start the child's engine now".
    RouteCheck {
        #[command(flatten)]
        args: Box<routecheck::RouteCheckArgs>,
    },
    /// Check 43 (route-follow): prints "restart the child's agent now" and waits until the
    /// parent's table lost and regained both hosts and a call to the grandchild works.
    RouteFollow {
        #[command(flatten)]
        args: Box<routecheck::RouteFollowArgs>,
    },
    /// Check 44 (failover): the grandchild has the parent as its second destination; the child
    /// stops (agent and engine) and comes back, as the printed lines ask.
    Failover {
        #[command(flatten)]
        args: Box<routecheck::FailoverArgs>,
    },
    /// Check 45 (failover-independent): the grandchild's second destination does not receive
    /// it before; the child stops (agent and engine), as the printed lines ask.
    FailoverIndependent {
        #[command(flatten)]
        args: Box<movecheck::MoveArgs>,
    },
    /// Check 46 (two-parents): the parent and the child stream to each other; their engines'
    /// links, tables and calls.
    TwoParents {
        #[command(flatten)]
        args: Box<movecheck::TwoParentsArgs>,
    },
    /// Check 47 (two-parents-failover): from the state of check 46 the child stops and comes
    /// back (agent and engine), as the printed lines ask.
    TwoParentsFailover {
        #[command(flatten)]
        args: Box<movecheck::MoveArgs>,
    },
    /// Checks 48 to 52 on the chain's engines: the census of the subtree (all answer, a child's
    /// engine stopped, refused to a child, a version 1 engine) and a call repeated over an
    /// engine's restart. Prints lines that ask the script to stop, start or restart engines.
    CensusCheck {
        #[command(flatten)]
        args: Box<censuscheck::CensusCheckArgs>,
    },
    /// Check 53 (census-two-parents): the parent and the child stream to each other; the census
    /// from each of their engines.
    CensusTwoParents {
        #[command(flatten)]
        args: Box<censuscheck::CensusTwoParentsArgs>,
    },
    /// The scale load: many nodes in one process, each a link manager that dials the parent
    /// agent's port; a control socket reports and drives them. Until SIGTERM or `stop`.
    Load {
        #[command(flatten)]
        args: load::LoadArgs,
    },
    /// Checks 62 to 67 (task 5c): a parent's and a child's link manager in this process, linked
    /// over the loopback; run inside a network namespace whose loopback delays, loses or drops
    /// packets. One check per run.
    #[command(name = "netcheck")]
    NetCheck {
        #[command(flatten)]
        args: Box<netcheck::NetCheckArgs>,
    },
}

/// The hand-over checks; they run only when `--agent` is given.
#[derive(clap::Args)]
struct LinkArgs {
    /// The agent's web port as host:port, where link connections are dialled.
    #[arg(long)]
    agent: Option<String>,
    /// The agent's process id, to compare its open descriptors before and after many hand-overs.
    #[arg(long)]
    agent_pid: Option<u32>,
    /// The agent has a TLS certificate for this port.
    #[arg(long)]
    expect_tls_available: bool,
    /// The port forces TLS.
    #[arg(long)]
    expect_tls_required: bool,
    /// Speak TLS for the HTTP requests (a port with a certificate redirects plain HTTP).
    #[arg(long)]
    http_tls: bool,
}

fn main() -> std::process::ExitCode {
    let cli = <Cli as clap::Parser>::parse();

    match cli.command {
        Command::Attach { target } => attach(target.socket()),
        Command::Check {
            target,
            expect_guid,
            links,
            parents,
            nodes,
        } => check(
            &target.socket(),
            expect_guid.as_deref(),
            &links,
            &parents,
            &nodes,
        ),
        Command::Follow { args } => parents::follow(&args),
        Command::NodesPages { args } => nodes::pages(&args),
        Command::NodesFollow { args } => nodes::follow(&args),
        Command::Engine { args } => engine::engine(&args),
        Command::Control { args } => engine::control(&args),
        Command::Dial { args } => linkcheck::dial(&args),
        Command::LinkCheck { args } => linkcheck::link_check(&args),
        Command::Relink { args } => linkcheck::relink(&args),
        Command::RouteCheck { args } => routecheck::route_check(&args),
        Command::RouteFollow { args } => routecheck::route_follow(&args),
        Command::Failover { args } => routecheck::failover(&args),
        Command::FailoverIndependent { args } => movecheck::failover_independent(&args),
        Command::TwoParents { args } => movecheck::two_parents(&args),
        Command::TwoParentsFailover { args } => movecheck::two_parents_failover(&args),
        Command::CensusCheck { args } => censuscheck::census_check(&args),
        Command::CensusTwoParents { args } => censuscheck::census_two_parents(&args),
        Command::Load { args } => load::load(&args),
        Command::NetCheck { args } => netcheck::netcheck(&args),
    }
}

fn attach(socket: PathBuf) -> std::process::ExitCode {
    tracing_subscriber::fmt()
        .with_writer(std::io::stderr)
        .init();

    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .expect("build the tokio runtime");

    runtime.block_on(async move {
        let config = netdata_engine_channel::Config {
            socket,
            name: "probe".to_string(),
            accepts_links: false,
        };
        let (_channel, mut events) = netdata_engine_channel::Channel::spawn(config);

        loop {
            tokio::select! {
                _ = tokio::signal::ctrl_c() => break,
                event = events.recv() => match event {
                    Some(netdata_engine_channel::Event::Attached(id)) => println!(
                        "attached: machine_guid={} hostname={} agent_version={} link_certificate={:?}",
                        id.machine_guid, id.hostname, id.agent_version, id.link_certificate
                    ),
                    // the API key's Debug does not print it
                    Some(netdata_engine_channel::Event::Parents(parents)) => println!("parents: {parents:?}"),
                    Some(netdata_engine_channel::Event::Nodes(nodes)) => println!("nodes: {nodes:?}"),
                    Some(netdata_engine_channel::Event::Detached(reason)) => println!("detached: {reason}"),
                    // attach does not accept links, so the agent never hands one over
                    Some(netdata_engine_channel::Event::Connection(passed)) => println!(
                        "unexpected connection from {}:{}", passed.client_ip, passed.client_port
                    ),
                    None => break,
                },
            }
        }
    });

    std::process::ExitCode::SUCCESS
}

// --------------------------------------------------------------------------------------------------------------------
// raw frames, for the checks that need a misbehaving engine

pub(crate) struct Raw {
    stream: std::os::unix::net::UnixStream,
}

/// What a read from the agent gave.
pub(crate) enum Answer {
    Frame(pb::Frame),
    Closed,
}

impl Raw {
    pub(crate) fn connect(socket: &Path) -> Result<Raw, String> {
        let stream = std::os::unix::net::UnixStream::connect(socket)
            .map_err(|e| format!("cannot connect to {}: {e}", socket.display()))?;
        stream
            .set_read_timeout(Some(READ_TIMEOUT))
            .map_err(|e| e.to_string())?;
        Ok(Raw { stream })
    }

    fn send_bytes(&mut self, bytes: &[u8]) -> Result<(), String> {
        self.stream
            .write_all(bytes)
            .map_err(|e| format!("write failed: {e}"))
    }

    fn send_body(&mut self, id: u64, body: Option<pb::frame::Body>) -> Result<(), String> {
        let frame = pb::Frame { id, body };
        let mut buf = (frame.encoded_len() as u32).to_be_bytes().to_vec();
        frame.encode(&mut buf).map_err(|e| e.to_string())?;
        self.send_bytes(&buf)
    }

    fn send_hello(
        &mut self,
        id: u64,
        min: u32,
        max: u32,
        accepts_links: bool,
    ) -> Result<(), String> {
        let hello = pb::Hello {
            version_min: min,
            version_max: max,
            name: "probe".to_string(),
            accepts_links,
        };
        self.send_body(id, Some(pb::frame::Body::Hello(hello)))
    }

    /// The next frame other than `Parents` and `Nodes`, which the agent may send
    /// at any time, or `Closed` when the agent ended the connection.
    fn read(&mut self) -> Result<Answer, String> {
        loop {
            match self.read_raw()? {
                Answer::Frame(pb::Frame {
                    body: Some(pb::frame::Body::Parents(_) | pb::frame::Body::Nodes(_)),
                    ..
                }) => continue,
                answer => return Ok(answer),
            }
        }
    }

    /// The next frame, or `Closed` when the agent ended the connection.
    pub(crate) fn read_raw(&mut self) -> Result<Answer, String> {
        let mut len = [0u8; 4];
        if !self.read_exact(&mut len)? {
            return Ok(Answer::Closed);
        }

        let len = u32::from_be_bytes(len) as usize;
        if len > MAX_FRAME {
            return Err(format!("the agent sent a frame of {len} bytes"));
        }

        let mut buf = vec![0u8; len];
        if !self.read_exact(&mut buf)? {
            return Err("the agent closed in the middle of a frame".to_string());
        }

        pb::Frame::decode(buf.as_slice())
            .map(Answer::Frame)
            .map_err(|e| format!("the agent sent a frame that does not decode: {e}"))
    }

    /// Fills `buf`; false when the connection ended before the first byte.
    fn read_exact(&mut self, buf: &mut [u8]) -> Result<bool, String> {
        let mut got = 0;
        while got < buf.len() {
            match self.stream.read(&mut buf[got..]) {
                Ok(0) if got == 0 => return Ok(false),
                Ok(0) => return Err("the connection ended in the middle of a frame".to_string()),
                Ok(n) => got += n,
                Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
                Err(e) if e.kind() == std::io::ErrorKind::ConnectionReset && got == 0 => {
                    return Ok(false);
                }
                Err(e)
                    if matches!(
                        e.kind(),
                        std::io::ErrorKind::WouldBlock | std::io::ErrorKind::TimedOut
                    ) =>
                {
                    return Err(format!("nothing from the agent within {READ_TIMEOUT:?}"));
                }
                Err(e) => return Err(format!("read failed: {e}")),
            }
        }
        Ok(true)
    }

    fn expect_closed(&mut self) -> Result<(), String> {
        match self.read()? {
            Answer::Closed => Ok(()),
            Answer::Frame(frame) => Err(format!(
                "the connection stayed open and sent {}",
                describe(&frame)
            )),
        }
    }

    fn expect_body(&mut self) -> Result<(u64, pb::frame::Body), String> {
        match self.read()? {
            Answer::Closed => Err("the agent closed the connection".to_string()),
            Answer::Frame(pb::Frame {
                id,
                body: Some(body),
            }) => Ok((id, body)),
            Answer::Frame(frame) => Err(format!("a frame with no body: {}", describe(&frame))),
        }
    }

    /// Sends a hello and returns the agent's answer, checking that it repeats the id.
    pub(crate) fn hello(
        &mut self,
        min: u32,
        max: u32,
        accepts_links: bool,
    ) -> Result<pb::frame::Body, String> {
        self.send_hello(7, min, max, accepts_links)?;
        let (id, body) = self.expect_body()?;
        if id != 7 {
            return Err(format!("the answer has id {id}, not the hello's 7"));
        }
        Ok(body)
    }
}

/// A frame for messages: bodies that carry a stream API key are named, never printed.
fn describe(frame: &pb::Frame) -> String {
    match &frame.body {
        Some(body) => format!("id {} {}", frame.id, describe_body(body)),
        None => format!("id {} with no body", frame.id),
    }
}

pub(crate) fn describe_body(body: &pb::frame::Body) -> String {
    match body {
        pb::frame::Body::Parents(_) => "Parents".to_string(),
        pb::frame::Body::ValidateStreamKey(_) => "ValidateStreamKey".to_string(),
        other => format!("{other:?}"),
    }
}

pub(crate) fn expect_welcome(body: pb::frame::Body) -> Result<pb::Welcome, String> {
    match body {
        pb::frame::Body::Welcome(welcome) => Ok(welcome),
        other => Err(format!("expected welcome, got {}", describe_body(&other))),
    }
}

fn expect_refused(
    body: pb::frame::Body,
    reason: pb::refused::Reason,
) -> Result<pb::Refused, String> {
    match body {
        pb::frame::Body::Refused(refused) if refused.reason == reason as i32 => Ok(refused),
        other => Err(format!(
            "expected refused with {reason:?}, got {}",
            describe_body(&other)
        )),
    }
}

/// An attached raw engine.
fn attached(socket: &Path, accepts_links: bool) -> Result<Raw, String> {
    let mut raw = Raw::connect(socket)?;
    expect_welcome(raw.hello(1, 1, accepts_links)?)?;
    Ok(raw)
}

/// Attaches, retrying while the agent may still be processing an earlier close.
fn attached_eventually(socket: &Path, accepts_links: bool) -> Result<Raw, String> {
    let deadline = Instant::now() + RETRY_FOR;
    loop {
        match attached(socket, accepts_links) {
            Ok(raw) => return Ok(raw),
            Err(e) if Instant::now() >= deadline => return Err(e),
            Err(_) => std::thread::sleep(Duration::from_millis(50)),
        }
    }
}

// --------------------------------------------------------------------------------------------------------------------
// the conformance checks

fn check_attach(socket: &Path, expect_guid: Option<&str>) -> Result<(), String> {
    let mut raw = Raw::connect(socket)?;
    let welcome = expect_welcome(raw.hello(1, 1, false)?)?;

    if welcome.version != 1 {
        return Err(format!("welcome has version {}", welcome.version));
    }

    let Some(id) = welcome.identity else {
        return Err("welcome has no identity".to_string());
    };
    if id.machine_guid.is_empty() || id.hostname.is_empty() || id.agent_version.is_empty() {
        return Err(format!("identity has an empty field: {id:?}"));
    }

    if let Some(guid) = expect_guid {
        if id.machine_guid != guid {
            return Err(format!(
                "machine GUID is {}, expected {guid}",
                id.machine_guid
            ));
        }
    }

    Ok(())
}

fn check_version_refused(socket: &Path) -> Result<(), String> {
    let mut raw = Raw::connect(socket)?;
    let refused = expect_refused(raw.hello(2, 3, false)?, pb::refused::Reason::Version)?;

    if (refused.version_min, refused.version_max) != (1, 1) {
        return Err(format!(
            "the agent's range is {}..={}, expected 1..=1",
            refused.version_min, refused.version_max
        ));
    }

    raw.expect_closed()
}

fn check_links_single(socket: &Path) -> Result<(), String> {
    let first = attached(socket, true).map_err(|e| format!("first engine with links: {e}"))?;

    let mut second = Raw::connect(socket)?;
    expect_refused(second.hello(1, 1, true)?, pb::refused::Reason::LinksTaken)
        .map_err(|e| format!("second engine with links: {e}"))?;
    second.expect_closed()?;

    let _third =
        attached(socket, false).map_err(|e| format!("second engine without links: {e}"))?;

    drop(first);
    let _fourth = attached_eventually(socket, true)
        .map_err(|e| format!("engine with links after the first left: {e}"))?;

    Ok(())
}

fn check_first_frame(socket: &Path) -> Result<(), String> {
    let mut raw = Raw::connect(socket)?;
    raw.send_body(1, Some(pb::frame::Body::Unsupported(pb::Unsupported {})))?;
    raw.expect_closed()
}

/// A frame with only an id and field 1000, which no version of the schema has.
fn unknown_request(id: u8) -> Vec<u8> {
    let body = [0x08, id, 0xC0, 0x3E, 0x01];
    let mut buf = (body.len() as u32).to_be_bytes().to_vec();
    buf.extend_from_slice(&body);
    buf
}

fn check_unknown_request(socket: &Path) -> Result<(), String> {
    let mut raw = attached(socket, false)?;

    for id in [77u8, 78] {
        raw.send_bytes(&unknown_request(id))?;
        match raw.expect_body()? {
            (got, pb::frame::Body::Unsupported(_)) if got == u64::from(id) => {}
            (got, body) => {
                return Err(format!(
                    "request {id} got id {got} with {}",
                    describe_body(&body)
                ));
            }
        }
    }

    Ok(())
}

fn check_oversized(socket: &Path) -> Result<(), String> {
    let mut raw = attached(socket, false)?;
    raw.send_bytes(&(MAX_FRAME as u32 + 1).to_be_bytes())?;
    raw.expect_closed()?;

    attached(socket, false)
        .map(drop)
        .map_err(|e| format!("attach afterwards: {e}"))
}

fn check_garbage(socket: &Path) -> Result<(), String> {
    let mut raw = attached(socket, false)?;
    // field 1 with wire type 7, which does not exist
    raw.send_bytes(&[0, 0, 0, 2, 0x0f, 0x0f])?;
    raw.expect_closed()?;

    attached(socket, false)
        .map(drop)
        .map_err(|e| format!("attach afterwards: {e}"))
}

fn check_too_many(socket: &Path) -> Result<(), String> {
    let mut engines = Vec::new();
    for i in 0..MAX_ENGINES {
        engines.push(attached(socket, false).map_err(|e| format!("engine {}: {e}", i + 1))?);
    }

    let mut ninth = Raw::connect(socket)?;
    expect_refused(
        ninth.hello(1, 1, false)?,
        pb::refused::Reason::TooManyEngines,
    )
    .map_err(|e| format!("engine {}: {e}", MAX_ENGINES + 1))?;
    ninth.expect_closed()
}

fn check_socket_private(socket: &Path) -> Result<(), String> {
    let dir = socket
        .parent()
        .ok_or_else(|| format!("{} has no directory", socket.display()))?;
    let meta = std::fs::symlink_metadata(dir).map_err(|e| format!("{}: {e}", dir.display()))?;
    let own_uid = unsafe { libc::geteuid() };

    if !meta.is_dir() {
        return Err(format!("{} is not a directory", dir.display()));
    }
    if meta.mode() & 0o7777 != 0o700 {
        return Err(format!(
            "{} has mode {:o}",
            dir.display(),
            meta.mode() & 0o7777
        ));
    }
    if meta.uid() != own_uid {
        return Err(format!(
            "{} is owned by uid {}, not {own_uid}",
            dir.display(),
            meta.uid()
        ));
    }

    Ok(())
}

fn check(
    socket: &Path,
    expect_guid: Option<&str>,
    links: &LinkArgs,
    parent_args: &parents::ParentArgs,
    node_args: &nodes::NodeArgs,
) -> std::process::ExitCode {
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .enable_all()
        .build()
        .expect("build the tokio runtime");

    // check 22 brackets every other check: it records the child's stream connections first
    let parent_checks = parents::Checks::new(&runtime, socket, parent_args);
    let stream_before = parent_checks.as_ref().map(|p| p.stream_connection());

    let mut checks: Vec<Check> = vec![
        ("attach", Box::new(|| check_attach(socket, expect_guid))),
        (
            "version-refused",
            Box::new(|| check_version_refused(socket)),
        ),
        ("links-single", Box::new(|| check_links_single(socket))),
        ("first-frame", Box::new(|| check_first_frame(socket))),
        (
            "unknown-request",
            Box::new(|| check_unknown_request(socket)),
        ),
        ("oversized", Box::new(|| check_oversized(socket))),
        ("garbage", Box::new(|| check_garbage(socket))),
        ("too-many", Box::new(|| check_too_many(socket))),
        ("socket-private", Box::new(|| check_socket_private(socket))),
    ];

    if let Some(agent) = links.agent.as_deref() {
        let t = Links {
            runtime: &runtime,
            socket,
            agent,
            args: links,
        };
        checks.push(("handover", Box::new(move || t.handover())));
        checks.push(("handover-one-byte", Box::new(move || t.handover_one_byte())));
        checks.push((
            "handover-refused-no-engine",
            Box::new(move || t.refused_no_engine()),
        ));
        checks.push(("http-unchanged", Box::new(move || t.http_unchanged())));
        checks.push(("handover-many", Box::new(move || t.handover_many())));
        checks.push(("handover-flags", Box::new(move || t.handover_flags())));
        checks.push((
            "engine-not-reading",
            Box::new(move || t.engine_not_reading()),
        ));
    }

    if let Some(p) = &parent_checks {
        p.add(&mut checks);
    }

    let node_checks = nodes::Checks::new(
        &runtime,
        socket,
        node_args,
        parent_args.child_run_dir.as_deref(),
        links.agent.as_deref(),
        links.http_tls,
        parent_args.key_valid.as_deref(),
    );
    node_checks.add(&mut checks);

    let mut failed = 0;
    for (name, run) in checks {
        match run() {
            Ok(()) => println!("PASS {name}"),
            Err(e) => {
                println!("FAIL {name}: {e}");
                failed += 1;
            }
        }

        // the engines a check left behind are gone before the next one counts them
        std::thread::sleep(Duration::from_millis(100));
    }

    if let (Some(p), Some(before)) = (&parent_checks, stream_before) {
        match p.stream_unchanged(before) {
            Ok(()) => println!("PASS stream-unchanged"),
            Err(e) => {
                println!("FAIL stream-unchanged: {e}");
                failed += 1;
            }
        }
    }

    if failed == 0 {
        std::process::ExitCode::SUCCESS
    } else {
        std::process::ExitCode::FAILURE
    }
}

// --------------------------------------------------------------------------------------------------------------------
// the hand-over checks

/// What a link connection starts with.
const OPENING: [u8; 8] = [0x1E, b'N', b'D', b'L', b'I', b'N', b'K', b'1'];
const NONCE_LEN: usize = 16;
const EVENT_WAIT: Duration = Duration::from_secs(3);
const REFUSED_WITHIN: Duration = Duration::from_millis(100);
const MANY: usize = 200;
const MAX_WAITING: usize = 64;
/// Bounds engine-not-reading: the agent's socket to the engine buffers a few
/// hundred connection frames before the agent itself holds any.
const NOT_READING_LIMIT: usize = 600;

#[derive(Clone, Copy)]
struct Links<'a> {
    runtime: &'a tokio::runtime::Runtime,
    socket: &'a Path,
    agent: &'a str,
    args: &'a LinkArgs,
}

/// An engine attached with `accepts_links` through the library.
struct LinksEngine {
    _channel: netdata_engine_channel::Channel,
    events: tokio::sync::mpsc::Receiver<netdata_engine_channel::Event>,
}

pub(crate) fn nonce() -> Result<[u8; NONCE_LEN], String> {
    let mut nonce = [0u8; NONCE_LEN];
    std::fs::File::open("/dev/urandom")
        .and_then(|mut f| f.read_exact(&mut nonce))
        .map_err(|e| format!("cannot read random bytes: {e}"))?;
    Ok(nonce)
}

#[cfg(not(target_os = "macos"))]
fn open_descriptors(pid: u32) -> Result<usize, String> {
    std::fs::read_dir(format!("/proc/{pid}/fd"))
        .map(|dir| dir.count())
        .map_err(|e| format!("/proc/{pid}/fd: {e}"))
}

// macOS has no /proc; the kernel lists a process's descriptors through proc_pidinfo.
#[cfg(target_os = "macos")]
fn open_descriptors(pid: u32) -> Result<usize, String> {
    let entry = std::mem::size_of::<libc::proc_fdinfo>();
    let pid = pid as libc::c_int;

    // without a buffer it returns the room to allocate, with some to spare
    let room =
        unsafe { libc::proc_pidinfo(pid, libc::PROC_PIDLISTFDS, 0, std::ptr::null_mut(), 0) };
    if room <= 0 {
        return Err(format!(
            "proc_pidinfo({pid}): {}",
            std::io::Error::last_os_error()
        ));
    }

    let mut list: Vec<libc::proc_fdinfo> = Vec::with_capacity(room as usize / entry + 1);
    let filled = unsafe {
        libc::proc_pidinfo(
            pid,
            libc::PROC_PIDLISTFDS,
            0,
            list.as_mut_ptr().cast(),
            (list.capacity() * entry) as libc::c_int,
        )
    };
    if filled <= 0 {
        return Err(format!(
            "proc_pidinfo({pid}): {}",
            std::io::Error::last_os_error()
        ));
    }

    Ok(filled as usize / entry)
}

/// The status code of `GET /api/v1/info`, over plain TCP or TLS.
fn http_status(agent: &str, tls: bool) -> Result<u16, String> {
    let tcp = std::net::TcpStream::connect(agent).map_err(|e| format!("connect {agent}: {e}"))?;
    tcp.set_read_timeout(Some(READ_TIMEOUT))
        .map_err(|e| e.to_string())?;

    let request = b"GET /api/v1/info HTTP/1.1\r\nHost: localhost\r\nConnection: close\r\n\r\n";
    let head = if tls {
        let mut stream = tls_client(tcp)?;
        stream
            .write_all(request)
            .map_err(|e| format!("TLS write: {e}"))?;
        read_status_line(&mut stream)?
    } else {
        let mut stream = tcp;
        stream
            .write_all(request)
            .map_err(|e| format!("write: {e}"))?;
        read_status_line(&mut stream)?
    };

    let code = head
        .split(' ')
        .nth(1)
        .and_then(|code| code.parse::<u16>().ok())
        .ok_or_else(|| format!("not an HTTP status line: {head:?}"))?;
    Ok(code)
}

fn read_status_line(stream: &mut impl Read) -> Result<String, String> {
    let mut line = Vec::new();
    let mut byte = [0u8; 1];
    while !line.ends_with(b"\r\n") && line.len() < 256 {
        match stream.read(&mut byte) {
            Ok(0) => break,
            Ok(_) => line.push(byte[0]),
            Err(e) => return Err(format!("reading the reply: {e}")),
        }
    }
    Ok(String::from_utf8_lossy(&line).trim_end().to_string())
}

fn expect_http_200(agent: &str, tls: bool, when: &str) -> Result<(), String> {
    match http_status(agent, tls)? {
        200 => Ok(()),
        code => Err(format!("{when}: GET /api/v1/info answered {code}")),
    }
}

/// Accepts any certificate: the checks test the agent's behaviour, not its
/// certificate.
#[derive(Debug)]
struct AnyCertificate(std::sync::Arc<rustls::crypto::CryptoProvider>);

impl rustls::client::danger::ServerCertVerifier for AnyCertificate {
    fn verify_server_cert(
        &self,
        _end_entity: &rustls::pki_types::CertificateDer<'_>,
        _intermediates: &[rustls::pki_types::CertificateDer<'_>],
        _server_name: &rustls::pki_types::ServerName<'_>,
        _ocsp_response: &[u8],
        _now: rustls::pki_types::UnixTime,
    ) -> Result<rustls::client::danger::ServerCertVerified, rustls::Error> {
        Ok(rustls::client::danger::ServerCertVerified::assertion())
    }

    fn verify_tls12_signature(
        &self,
        message: &[u8],
        cert: &rustls::pki_types::CertificateDer<'_>,
        dss: &rustls::DigitallySignedStruct,
    ) -> Result<rustls::client::danger::HandshakeSignatureValid, rustls::Error> {
        rustls::crypto::verify_tls12_signature(
            message,
            cert,
            dss,
            &self.0.signature_verification_algorithms,
        )
    }

    fn verify_tls13_signature(
        &self,
        message: &[u8],
        cert: &rustls::pki_types::CertificateDer<'_>,
        dss: &rustls::DigitallySignedStruct,
    ) -> Result<rustls::client::danger::HandshakeSignatureValid, rustls::Error> {
        rustls::crypto::verify_tls13_signature(
            message,
            cert,
            dss,
            &self.0.signature_verification_algorithms,
        )
    }

    fn supported_verify_schemes(&self) -> Vec<rustls::SignatureScheme> {
        self.0.signature_verification_algorithms.supported_schemes()
    }
}

pub(crate) fn tls_client(
    tcp: std::net::TcpStream,
) -> Result<rustls::StreamOwned<rustls::ClientConnection, std::net::TcpStream>, String> {
    let provider = std::sync::Arc::new(rustls::crypto::ring::default_provider());

    let config = rustls::ClientConfig::builder_with_provider(provider.clone())
        .with_safe_default_protocol_versions()
        .map_err(|e| e.to_string())?
        .dangerous()
        .with_custom_certificate_verifier(std::sync::Arc::new(AnyCertificate(provider)))
        .with_no_client_auth();

    let name = rustls::pki_types::ServerName::try_from("localhost")
        .map_err(|e| e.to_string())?
        .to_owned();
    let connection = rustls::ClientConnection::new(std::sync::Arc::new(config), name)
        .map_err(|e| e.to_string())?;
    Ok(rustls::StreamOwned::new(connection, tcp))
}

impl Links<'_> {
    fn dial(&self) -> Result<std::net::TcpStream, String> {
        let stream = std::net::TcpStream::connect(self.agent)
            .map_err(|e| format!("connect {}: {e}", self.agent))?;
        stream
            .set_read_timeout(Some(READ_TIMEOUT))
            .map_err(|e| e.to_string())?;
        stream.set_nodelay(true).map_err(|e| e.to_string())?;
        Ok(stream)
    }

    /// Attaches with `accepts_links`, waiting while an engine of an earlier
    /// check may still hold the link connections.
    fn attach_links(&self) -> Result<LinksEngine, String> {
        let config = netdata_engine_channel::Config {
            socket: self.socket.to_path_buf(),
            name: "probe".to_string(),
            accepts_links: true,
        };

        self.runtime.block_on(async {
            let (channel, mut events) = netdata_engine_channel::Channel::spawn(config);
            let deadline = tokio::time::Instant::now() + EVENT_WAIT;

            loop {
                match tokio::time::timeout_at(deadline, events.recv()).await {
                    Ok(Some(netdata_engine_channel::Event::Attached(_))) => {
                        return Ok(LinksEngine {
                            _channel: channel,
                            events,
                        });
                    }
                    Ok(Some(_)) => continue,
                    Ok(None) => return Err("the channel task ended".to_string()),
                    Err(_) => {
                        return Err(format!(
                            "not attached with accepts_links within {EVENT_WAIT:?}"
                        ));
                    }
                }
            }
        })
    }

    fn next_connection(
        &self,
        engine: &mut LinksEngine,
    ) -> Result<netdata_engine_channel::PassedConnection, String> {
        self.runtime.block_on(async {
            loop {
                match tokio::time::timeout(EVENT_WAIT, engine.events.recv()).await {
                    Ok(Some(netdata_engine_channel::Event::Connection(passed))) => {
                        return Ok(passed);
                    }
                    Ok(Some(netdata_engine_channel::Event::Detached(reason))) => {
                        return Err(format!("detached while waiting for a connection: {reason}"));
                    }
                    Ok(Some(_)) => continue,
                    Ok(None) => return Err("the channel task ended".to_string()),
                    Err(_) => return Err(format!("no connection within {EVENT_WAIT:?}")),
                }
            }
        })
    }

    /// Dials one link connection and checks that it arrives untouched and that
    /// a reply reaches the dialler. With `split`, the first byte goes alone.
    fn handover_once(
        &self,
        engine: &mut LinksEngine,
        split: bool,
    ) -> Result<netdata_engine_channel::PassedConnection, String> {
        let nonce = nonce()?;
        let mut sent = OPENING.to_vec();
        sent.extend_from_slice(&nonce);

        let mut dialler = self.dial()?;
        if split {
            dialler
                .write_all(&sent[..1])
                .map_err(|e| format!("write: {e}"))?;
            std::thread::sleep(Duration::from_millis(300));
            dialler
                .write_all(&sent[1..])
                .map_err(|e| format!("write: {e}"))?;
        } else {
            dialler
                .write_all(&sent)
                .map_err(|e| format!("write: {e}"))?;
        }

        let mut passed = self.next_connection(engine)?;

        let got = self.runtime.block_on(async {
            use tokio::io::{AsyncReadExt, AsyncWriteExt};

            let mut got = vec![0u8; sent.len()];
            tokio::time::timeout(EVENT_WAIT, passed.stream.read_exact(&mut got))
                .await
                .map_err(|_| "the passed stream gave too few bytes in time".to_string())?
                .map_err(|e| format!("reading the passed stream: {e}"))?;

            passed
                .stream
                .write_all(&nonce)
                .await
                .map_err(|e| format!("writing the passed stream: {e}"))?;
            Ok::<_, String>(got)
        })?;

        if got != sent {
            return Err(format!(
                "the passed stream gave {got:02x?}, the dialler sent {sent:02x?}"
            ));
        }

        let mut reply = [0u8; NONCE_LEN];
        dialler
            .read_exact(&mut reply)
            .map_err(|e| format!("the reply did not reach the dialler: {e}"))?;
        if reply != nonce {
            return Err("the dialler read a different reply".to_string());
        }

        Ok(passed)
    }

    fn handover(&self) -> Result<(), String> {
        let mut engine = self.attach_links()?;
        self.handover_once(&mut engine, false).map(drop)
    }

    fn handover_one_byte(&self) -> Result<(), String> {
        let mut engine = self.attach_links()?;
        self.handover_once(&mut engine, true).map(drop)
    }

    fn refused_no_engine(&self) -> Result<(), String> {
        // the link connections are free, and nobody holds them
        drop(attached_eventually(self.socket, true)?);
        std::thread::sleep(Duration::from_millis(100));

        let mut dialler = self.dial()?;
        dialler
            .write_all(&OPENING)
            .map_err(|e| format!("write: {e}"))?;
        let start = Instant::now();

        let mut buf = [0u8; 1];
        let result = dialler.read(&mut buf);
        let elapsed = start.elapsed();

        match result {
            Err(e) if e.kind() == std::io::ErrorKind::ConnectionReset => {
                if elapsed > REFUSED_WITHIN {
                    return Err(format!("reset after {elapsed:?}"));
                }
                Ok(())
            }
            Ok(0) => Err("closed without a reset".to_string()),
            Ok(_) => Err("the agent answered".to_string()),
            Err(e) => Err(format!("no reset: {e}")),
        }
    }

    fn http_unchanged(&self) -> Result<(), String> {
        let tls = self.args.http_tls;
        expect_http_200(self.agent, tls, "before")?;

        let mut engine = self.attach_links()?;
        let held = self.handover_once(&mut engine, false)?;
        expect_http_200(self.agent, tls, "during")?;
        drop(held);
        drop(engine);

        expect_http_200(self.agent, tls, "after")
    }

    fn handover_many(&self) -> Result<(), String> {
        let mut engine = self.attach_links()?;

        let before = match self.args.agent_pid {
            Some(pid) => Some(open_descriptors(pid)?),
            None => None,
        };

        for i in 0..MANY {
            self.handover_once(&mut engine, false)
                .map_err(|e| format!("connection {}: {e}", i + 1))?;
        }

        if let (Some(pid), Some(before)) = (self.args.agent_pid, before) {
            // the agent closes its copies right after sending them
            std::thread::sleep(Duration::from_millis(300));
            let after = open_descriptors(pid)?;
            if after.abs_diff(before) > 2 {
                return Err(format!(
                    "the agent had {before} open descriptors before and {after} after"
                ));
            }
        }

        Ok(())
    }

    fn handover_flags(&self) -> Result<(), String> {
        let mut engine = self.attach_links()?;
        let passed = self.handover_once(&mut engine, false)?;

        let got = (passed.tls_available, passed.tls_required);
        let expected = (
            self.args.expect_tls_available,
            self.args.expect_tls_required,
        );
        if got != expected {
            return Err(format!(
                "(tls_available, tls_required) is {got:?}, expected {expected:?}"
            ));
        }

        Ok(())
    }

    fn engine_not_reading(&self) -> Result<(), String> {
        // attached with accepts_links, and never reads again
        let _engine = attached_eventually(self.socket, true)?;

        let mut waiting = Vec::new();
        let mut refused_after = None;

        for i in 0..NOT_READING_LIMIT {
            let mut dialler = self.dial()?;
            dialler
                .set_read_timeout(Some(Duration::from_millis(30)))
                .map_err(|e| e.to_string())?;
            dialler
                .write_all(&OPENING)
                .map_err(|e| format!("write: {e}"))?;

            let mut buf = [0u8; 1];
            match dialler.read(&mut buf) {
                Err(e) if e.kind() == std::io::ErrorKind::ConnectionReset => {
                    refused_after = Some(i);
                    break;
                }
                Err(e)
                    if matches!(
                        e.kind(),
                        std::io::ErrorKind::WouldBlock | std::io::ErrorKind::TimedOut
                    ) =>
                {
                    waiting.push(dialler);
                }
                Ok(0) => return Err(format!("connection {} closed without a reset", i + 1)),
                Ok(_) => return Err(format!("connection {} got an answer", i + 1)),
                Err(e) => return Err(format!("connection {}: {e}", i + 1)),
            }
        }

        let Some(count) = refused_after else {
            return Err(format!(
                "no refusal after {NOT_READING_LIMIT} connections to an engine that does not read"
            ));
        };
        eprintln!("engine-not-reading: the first refusal came after {count} connections");

        if count < MAX_WAITING {
            return Err(format!(
                "refused after {count} connections, before {MAX_WAITING} could wait"
            ));
        }

        expect_http_200(self.agent, self.args.http_tls, "while refusing links")
    }
}
