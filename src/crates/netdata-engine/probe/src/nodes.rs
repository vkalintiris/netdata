//! Checks 23 to 29: the hosts an agent receives by streaming and the next hop
//! toward each, as the agent tells its engines in `Nodes` frames, and the
//! `sender_machine_guid` key of the `STREAM` request that carries the next hop.

use std::collections::{HashMap, HashSet};
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::time::Duration;

use netdata_engine_channel::{Event, NodeChange, NodeState, Nodes};

use crate::{Answer, Check, Raw, describe_body, expect_welcome, pb};

const ATTACH_WAIT: Duration = Duration::from_secs(3);
const SET_WAIT: Duration = Duration::from_secs(10);
const CHANGE_WAIT: Duration = Duration::from_secs(10);
/// A parent notices a closed connection that still waits for admission late.
const GONE_WAIT: Duration = Duration::from_secs(60);
const STREAM_TIMEOUT: Duration = Duration::from_secs(5);
/// How long the checks watch that no test host goes while its stream is open.
const STILL_OPEN: Duration = Duration::from_secs(2);
const NODES_PER_FRAME: usize = 128;

/// The prefix of the fixed test host GUIDs of check 26; the last field is the case.
const SYNTHETIC_PREFIX: &str = "e0e00026-0000-4000-8000-";
/// The prefix of the fixed test host GUIDs of check 27; the last field is the index.
const PAGES_PREFIX: &str = "e0e00027-0000-4000-8000-";
/// The sender_machine_guid of check 26's case with hops 2 and the key.
const SENDER: &str = "e0e0ffff-0000-4000-8000-000000000001";
/// The sender_machine_guid of check 26's case with hops 1 and another sender.
const OTHER_SENDER: &str = "e0e0ffff-0000-4000-8000-000000000002";

/// Checks 23, 25 and 29, and what 26 needs beside the hand-over options.
#[derive(clap::Args)]
pub(crate) struct NodeArgs {
    /// The run directory of an agent that receives no host by streaming (check 23).
    #[arg(long)]
    leaf_run_dir: Option<PathBuf>,
    /// The run directory of an agent that streams to the child (check 25).
    #[arg(long)]
    grandchild_run_dir: Option<PathBuf>,
    /// The target's access log, for the STREAM requests of the child (check 29).
    #[arg(long)]
    access_log: Option<PathBuf>,
}

/// Check 27.
#[derive(clap::Args)]
pub(crate) struct PagesArgs {
    /// The agent's run directory; the socket is <dir>/engine/channel.sock.
    #[arg(long)]
    run_dir: PathBuf,
    /// The agent's web port as host:port, where the STREAM requests go.
    #[arg(long)]
    agent: String,
    /// Speak TLS on the web port.
    #[arg(long)]
    http_tls: bool,
    /// An enabled stream API key of the agent.
    #[arg(long)]
    key_valid: String,
    /// How many streams to open.
    #[arg(long, default_value_t = 300)]
    count: usize,
    /// How long to wait for every host to be reported gone, in seconds.
    #[arg(long, default_value_t = 180)]
    timeout: u64,
}

/// Check 28.
#[derive(clap::Args)]
pub(crate) struct FollowArgs {
    /// The parent's run directory.
    #[arg(long)]
    run_dir: PathBuf,
    /// The run directory of the child that streams to it; restart it while the check waits.
    #[arg(long)]
    child_run_dir: PathBuf,
    /// The run directory of an agent that streams to the child.
    #[arg(long)]
    grandchild_run_dir: Option<PathBuf>,
    /// The overall limit, in seconds.
    #[arg(long, default_value_t = 300)]
    timeout: u64,
}

fn socket_of(run_dir: &Path) -> PathBuf {
    run_dir.join("engine").join("channel.sock")
}

/// The machine GUID of the agent behind `socket`, from its Welcome.
fn guid_of(socket: &Path) -> Result<String, String> {
    let mut raw = Raw::connect(socket)?;
    expect_welcome(raw.hello(1, 1, false)?)?
        .identity
        .map(|id| id.machine_guid)
        .filter(|guid| !guid.is_empty())
        .ok_or_else(|| format!("the welcome of {} has no machine GUID", socket.display()))
}

fn present(via: &str, hops: u32) -> NodeState {
    NodeState::Present {
        via: Some(via.to_string()),
        hops,
    }
}

// --------------------------------------------------------------------------------------------------------------------
// an engine attached through the library

struct Engine {
    _channel: netdata_engine_channel::Channel,
    events: tokio::sync::mpsc::Receiver<Event>,
}

impl Engine {
    async fn attach(socket: &Path) -> Result<Engine, String> {
        let config = netdata_engine_channel::Config {
            socket: socket.to_path_buf(),
            name: "probe".to_string(),
            accepts_links: false,
        };
        let (channel, mut events) = netdata_engine_channel::Channel::spawn(config);
        let deadline = tokio::time::Instant::now() + ATTACH_WAIT;

        loop {
            match tokio::time::timeout_at(deadline, events.recv()).await {
                Ok(Some(Event::Attached(_))) => {
                    return Ok(Engine {
                        _channel: channel,
                        events,
                    });
                }
                Ok(Some(_)) => continue,
                Ok(None) => return Err("the channel task ended".to_string()),
                Err(_) => {
                    return Err(format!(
                        "not attached to {} within {ATTACH_WAIT:?}",
                        socket.display()
                    ));
                }
            }
        }
    }

    /// The next `Nodes` frame before `deadline`.
    async fn next_nodes(&mut self, deadline: tokio::time::Instant) -> Result<Nodes, String> {
        loop {
            match tokio::time::timeout_at(deadline, self.events.recv()).await {
                Ok(Some(Event::Nodes(nodes))) => return Ok(nodes),
                Ok(Some(Event::Detached(reason))) => return Err(format!("detached: {reason}")),
                Ok(Some(Event::Attached(_))) => {
                    return Err("attached again: the set started over".to_string());
                }
                Ok(Some(_)) => continue,
                Ok(None) => return Err("the channel task ended".to_string()),
                Err(_) => return Err("no Nodes frame in time".to_string()),
            }
        }
    }

    /// The frames of the whole set, up to the one with `complete`.
    async fn whole_set(&mut self) -> Result<Vec<Nodes>, String> {
        let deadline = tokio::time::Instant::now() + SET_WAIT;
        let mut frames = Vec::new();

        loop {
            let nodes = self
                .next_nodes(deadline)
                .await
                .map_err(|e| format!("the whole set: {e}"))?;
            let complete = nodes.complete;
            frames.push(nodes);
            if complete {
                return Ok(frames);
            }
        }
    }

    /// Waits until every host of `expected` reached its state in a change
    /// frame. What the frames say about other hosts is ignored.
    async fn expect_changes(
        &mut self,
        mut expected: HashMap<String, NodeState>,
        wait: Duration,
    ) -> Result<(), String> {
        let deadline = tokio::time::Instant::now() + wait;
        let mut last = HashMap::new();

        while !expected.is_empty() {
            let nodes = match self.next_nodes(deadline).await {
                Ok(nodes) => nodes,
                Err(e) => {
                    let mut waiting: Vec<String> = Vec::new();
                    for (guid, state) in &expected {
                        waiting.push(format!(
                            "{guid}: expected {state:?}, last {:?}",
                            last.get(guid)
                        ));
                    }
                    waiting.sort();
                    return Err(format!("{e}; still waiting for {}", waiting.join("; ")));
                }
            };

            if nodes.complete {
                return Err("a change frame has complete set".to_string());
            }

            for change in nodes.changes {
                if expected.get(&change.machine_guid) == Some(&change.state) {
                    expected.remove(&change.machine_guid);
                }
                last.insert(change.machine_guid, change.state);
            }
        }

        Ok(())
    }

    /// Fails when a change frame within `wait` says one of `hosts` is gone:
    /// their streams are still open.
    async fn expect_none_gone(
        &mut self,
        hosts: &HashSet<String>,
        wait: Duration,
    ) -> Result<(), String> {
        let deadline = tokio::time::Instant::now() + wait;

        loop {
            let nodes = match self.next_nodes(deadline).await {
                Ok(nodes) => nodes,
                Err(_) if tokio::time::Instant::now() >= deadline => return Ok(()),
                Err(e) => return Err(e),
            };

            for change in nodes.changes {
                if change.state == NodeState::Gone && hosts.contains(&change.machine_guid) {
                    return Err(format!(
                        "{} went while its stream was still open",
                        change.machine_guid
                    ));
                }
            }
        }
    }
}

/// Every host of the whole set, with a check of its framing: at most 128 nodes
/// per frame, only the last frame complete, no host twice, no host gone.
fn set_of(frames: &[Nodes]) -> Result<HashMap<String, NodeState>, String> {
    let mut set = HashMap::new();

    for (i, frame) in frames.iter().enumerate() {
        if frame.changes.len() > NODES_PER_FRAME {
            return Err(format!(
                "frame {} of the whole set has {} nodes",
                i + 1,
                frame.changes.len()
            ));
        }
        if frame.complete != (i + 1 == frames.len()) {
            return Err(format!(
                "frame {} of {} of the whole set has complete {}",
                i + 1,
                frames.len(),
                frame.complete
            ));
        }

        for change in &frame.changes {
            if change.state == NodeState::Gone {
                return Err(format!(
                    "the whole set says {} is gone",
                    change.machine_guid
                ));
            }
            if set
                .insert(change.machine_guid.clone(), change.state.clone())
                .is_some()
            {
                return Err(format!("the whole set has {} twice", change.machine_guid));
            }
        }
    }

    Ok(set)
}

fn expect_in_set(
    set: &HashMap<String, NodeState>,
    guid: &str,
    expected: &NodeState,
    what: &str,
) -> Result<(), String> {
    match set.get(guid) {
        Some(state) if state == expected => Ok(()),
        Some(state) => Err(format!("{what} {guid} is {state:?}, expected {expected:?}")),
        None => Err(format!("{what} {guid} is not in the whole set")),
    }
}

// --------------------------------------------------------------------------------------------------------------------
// STREAM requests sent by the probe

trait Connection: Read + Write {}
impl<T: Read + Write> Connection for T {}

/// One STREAM request that the agent accepted; the stream lasts until this is dropped.
struct Stream {
    _conn: Box<dyn Connection>,
}

/// Opens a stream for `guid` with the valid key. The key reaches the agent only.
fn open_stream(
    agent: &str,
    tls: bool,
    key: &str,
    guid: &str,
    hops: u32,
    sender: Option<&str>,
) -> Result<Stream, String> {
    let tcp = std::net::TcpStream::connect(agent).map_err(|e| format!("connect {agent}: {e}"))?;
    tcp.set_read_timeout(Some(STREAM_TIMEOUT))
        .map_err(|e| e.to_string())?;

    let host = format!("probe-{guid}");
    let mut request = format!(
        "STREAM key={key}&hostname={host}&registry_hostname={host}&machine_guid={guid}\
         &update_every=1&hops={hops}"
    );
    if let Some(sender) = sender {
        request.push_str(&format!("&sender_machine_guid={sender}"));
    }
    request.push_str("&ver=1 HTTP/1.1\r\nUser-Agent: probe/1\r\nAccept: */*\r\n\r\n");

    let mut conn: Box<dyn Connection> = if tls {
        Box::new(crate::tls_client(tcp)?)
    } else {
        Box::new(tcp)
    };
    conn.write_all(request.as_bytes())
        .map_err(|e| format!("sending the STREAM request: {e}"))?;

    let mut reply = Vec::new();
    let mut buf = [0u8; 512];
    while !String::from_utf8_lossy(&reply).contains("Hit me baby") && reply.len() < 4096 {
        match conn.read(&mut buf) {
            Ok(0) => break,
            Ok(n) => reply.extend_from_slice(&buf[..n]),
            Err(_) => break,
        }
    }

    let reply = String::from_utf8_lossy(&reply);
    if !reply.contains("Hit me baby") {
        return Err(format!(
            "the STREAM request for {guid} was not accepted: {:?}",
            reply.trim()
        ));
    }

    Ok(Stream { _conn: conn })
}

// --------------------------------------------------------------------------------------------------------------------
// the checks that run inside `check`

pub(crate) struct Checks<'a> {
    runtime: &'a tokio::runtime::Runtime,
    socket: &'a Path,
    args: &'a NodeArgs,
    child_run_dir: Option<&'a Path>,
    agent: Option<&'a str>,
    http_tls: bool,
    key_valid: Option<&'a str>,
}

impl<'a> Checks<'a> {
    pub(crate) fn new(
        runtime: &'a tokio::runtime::Runtime,
        socket: &'a Path,
        args: &'a NodeArgs,
        child_run_dir: Option<&'a Path>,
        agent: Option<&'a str>,
        http_tls: bool,
        key_valid: Option<&'a str>,
    ) -> Checks<'a> {
        Checks {
            runtime,
            socket,
            args,
            child_run_dir,
            agent,
            http_tls,
            key_valid,
        }
    }

    pub(crate) fn add(&'a self, checks: &mut Vec<Check<'a>>) {
        if self.args.leaf_run_dir.is_some() {
            checks.push(("nodes-none", Box::new(move || self.nodes_none())));
        }
        if self.child_run_dir.is_some() {
            checks.push(("nodes-direct", Box::new(move || self.nodes_direct())));
        }
        if self.child_run_dir.is_some() && self.args.grandchild_run_dir.is_some() {
            checks.push(("nodes-chain", Box::new(move || self.nodes_chain())));
        }
        if self.agent.is_some() && self.key_valid.is_some() {
            checks.push(("nodes-synthetic", Box::new(move || self.nodes_synthetic())));
        }
        if self.child_run_dir.is_some() && self.args.access_log.is_some() {
            checks.push(("nodes-key-on-wire", Box::new(move || self.key_on_wire())));
        }
    }

    /// 23: an agent that receives no host sends, after Welcome and Parents, one
    /// empty Nodes frame with complete.
    fn nodes_none(&self) -> Result<(), String> {
        let leaf = self.args.leaf_run_dir.as_deref().unwrap_or(Path::new(""));
        let mut raw = Raw::connect(&socket_of(leaf))?;
        expect_welcome(raw.hello(1, 1, false)?)?;

        let mut bodies = Vec::new();
        for _ in 0..2 {
            match raw.read_raw()? {
                Answer::Frame(pb::Frame {
                    id: 0,
                    body: Some(body),
                }) => bodies.push(body),
                Answer::Frame(frame) => {
                    return Err(format!("a frame with id {} or no body", frame.id));
                }
                Answer::Closed => return Err("the agent closed after welcome".to_string()),
            }
        }

        match bodies.as_slice() {
            [pb::frame::Body::Parents(_), pb::frame::Body::Nodes(nodes)] => {
                if !nodes.nodes.is_empty() || !nodes.complete {
                    return Err(format!(
                        "expected one empty Nodes with complete, got {} nodes, complete {}",
                        nodes.nodes.len(),
                        nodes.complete
                    ));
                }
                Ok(())
            }
            [first, second] => Err(format!(
                "after welcome came {} and {}",
                describe_body(first),
                describe_body(second)
            )),
            _ => Err("fewer than two frames after welcome".to_string()),
        }
    }

    fn whole_set_of(&self, socket: &Path) -> Result<HashMap<String, NodeState>, String> {
        self.runtime.block_on(async {
            let mut engine = Engine::attach(socket).await?;
            let frames = engine.whole_set().await?;
            set_of(&frames)
        })
    }

    /// 24: the target's whole set holds the child's host, next hop itself, hops 1.
    fn nodes_direct(&self) -> Result<(), String> {
        let child_run_dir = self.child_run_dir.unwrap_or(Path::new(""));
        let child = guid_of(&socket_of(child_run_dir))?;

        let set = self.whole_set_of(self.socket)?;
        expect_in_set(&set, &child, &present(&child, 1), "the child")
    }

    /// 25: the grandchild's host is on the target through the child with hops 2,
    /// and on the child through itself with hops 1.
    fn nodes_chain(&self) -> Result<(), String> {
        let child_socket = socket_of(self.child_run_dir.unwrap_or(Path::new("")));
        let child = guid_of(&child_socket)?;
        let grandchild_run_dir = self
            .args
            .grandchild_run_dir
            .as_deref()
            .unwrap_or(Path::new(""));
        let grandchild = guid_of(&socket_of(grandchild_run_dir))?;

        let on_target = self.whole_set_of(self.socket)?;
        expect_in_set(
            &on_target,
            &grandchild,
            &present(&child, 2),
            "on the target, the grandchild",
        )?;

        let on_child = self.whole_set_of(&child_socket)?;
        expect_in_set(
            &on_child,
            &grandchild,
            &present(&grandchild, 1),
            "on the child, the grandchild",
        )
    }

    /// 26: STREAM requests sent by the probe show up as changes with the next hop
    /// the rules give, and go when their connections close.
    fn nodes_synthetic(&self) -> Result<(), String> {
        let agent = self.agent.unwrap_or_default();
        let key = self.key_valid.unwrap_or_default();
        let guid = |case: u32| format!("{SYNTHETIC_PREFIX}{case:012x}");

        // (case, hops, sender_machine_guid, the next hop expected)
        let cases: [(u32, u32, Option<&str>, Option<String>); 5] = [
            (1, 1, None, Some(guid(1))),
            (2, 1, Some(OTHER_SENDER), Some(guid(2))),
            (3, 2, Some(SENDER), Some(SENDER.to_string())),
            (4, 2, None, None),
            (5, 2, Some("not-a-uuid"), None),
        ];

        self.runtime.block_on(async {
            let mut engine = Engine::attach(self.socket).await?;
            let set = set_of(&engine.whole_set().await?)?;
            for (case, ..) in &cases {
                if set.contains_key(&guid(*case)) {
                    return Err(format!("test host {} is already received", guid(*case)));
                }
            }

            let mut streams = Vec::new();
            for (case, hops, sender, via) in &cases {
                let host = guid(*case);
                let stream = tokio::task::block_in_place(|| {
                    open_stream(agent, self.http_tls, key, &host, *hops, *sender)
                })
                .map_err(|e| format!("case {case}: {e}"))?;
                streams.push(stream);

                let expected = NodeState::Present {
                    via: via.clone(),
                    hops: *hops,
                };
                engine
                    .expect_changes(HashMap::from([(host, expected)]), CHANGE_WAIT)
                    .await
                    .map_err(|e| format!("case {case}: {e}"))?;
            }

            let mut open = HashSet::new();
            for (case, ..) in &cases {
                open.insert(guid(*case));
            }
            engine.expect_none_gone(&open, STILL_OPEN).await?;

            drop(streams);

            let mut gone = HashMap::new();
            for (case, ..) in &cases {
                gone.insert(guid(*case), NodeState::Gone);
            }
            engine
                .expect_changes(gone, GONE_WAIT)
                .await
                .map_err(|e| format!("after closing: {e}"))
        })
    }

    /// 29: the target's access log shows sender_machine_guid in the child's
    /// STREAM requests. The log lines carry the stream API key, so nothing of
    /// them is printed.
    fn key_on_wire(&self) -> Result<(), String> {
        let child_socket = socket_of(self.child_run_dir.unwrap_or(Path::new("")));
        let child = guid_of(&child_socket)?;

        // the child's own host, and the grandchild's host that the child forwards
        let mut hosts = vec![("the child's host", child.clone())];
        if let Some(dir) = self.args.grandchild_run_dir.as_deref() {
            hosts.push(("the grandchild's host", guid_of(&socket_of(dir))?));
        }

        let path = self.args.access_log.as_deref().unwrap_or(Path::new(""));
        let log = std::fs::read(path).map_err(|e| format!("{}: {e}", path.display()))?;
        let log = String::from_utf8_lossy(&log);

        for (what, guid) in hosts {
            let marker = format!("&machine_guid={guid}");
            let mut last = None;
            for line in log.lines() {
                if line.contains("req_method=STREAM") && line.contains(&marker) {
                    last = Some(line);
                }
            }
            let Some(line) = last else {
                return Err(format!(
                    "no STREAM request for {what} {guid} in the access log"
                ));
            };

            if !line.contains("sender_machine_guid=") {
                return Err(format!(
                    "the last STREAM request for {what} has no sender_machine_guid"
                ));
            }
            if !line.contains(&format!("&sender_machine_guid={child}")) {
                return Err(format!(
                    "the last STREAM request for {what} names a sender other than the child {child}"
                ));
            }
        }

        Ok(())
    }
}

// --------------------------------------------------------------------------------------------------------------------
// the checks that are commands of their own

fn runtime() -> tokio::runtime::Runtime {
    tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .enable_all()
        .build()
        .expect("build the tokio runtime")
}

fn verdict(name: &str, result: Result<(), String>) -> std::process::ExitCode {
    match result {
        Ok(()) => {
            println!("PASS {name}");
            std::process::ExitCode::SUCCESS
        }
        Err(e) => {
            println!("FAIL {name}: {e}");
            std::process::ExitCode::FAILURE
        }
    }
}

/// Check 27.
pub(crate) fn pages(args: &PagesArgs) -> std::process::ExitCode {
    verdict("nodes-pages", runtime().block_on(pages_check(args)))
}

async fn pages_check(args: &PagesArgs) -> Result<(), String> {
    let guids: Vec<String> = (0..args.count)
        .map(|i| format!("{PAGES_PREFIX}{i:012x}"))
        .collect();

    let started = std::time::Instant::now();
    let mut streams = Vec::with_capacity(guids.len());
    for guid in &guids {
        let stream = tokio::task::block_in_place(|| {
            open_stream(&args.agent, args.http_tls, &args.key_valid, guid, 1, None)
        })
        .map_err(|e| format!("stream {} of {}: {e}", streams.len() + 1, guids.len()))?;
        streams.push(stream);
    }
    eprintln!(
        "nodes-pages: {} streams open after {:?}",
        streams.len(),
        started.elapsed()
    );

    // every gain is in the table before the agent answers the request
    let mut engine = Engine::attach(&socket_of(&args.run_dir)).await?;
    let frames = engine.whole_set().await?;
    let set = set_of(&frames)?;

    let min_frames = guids.len().div_ceil(NODES_PER_FRAME);
    if frames.len() < min_frames {
        return Err(format!(
            "the whole set came in {} frames, expected at least {min_frames}",
            frames.len()
        ));
    }

    let mut missing = 0;
    for guid in &guids {
        if set.get(guid) != Some(&present(guid, 1)) {
            missing += 1;
        }
    }
    if missing > 0 {
        return Err(format!(
            "{missing} of {} test hosts are not in the whole set as present with next hop themselves",
            guids.len()
        ));
    }
    eprintln!(
        "nodes-pages: the whole set has {} hosts in {} frames",
        set.len(),
        frames.len()
    );

    let open: HashSet<String> = guids.iter().cloned().collect();
    engine.expect_none_gone(&open, STILL_OPEN).await?;

    drop(streams);
    let closed = std::time::Instant::now();

    let mut gone = HashMap::new();
    for guid in &guids {
        gone.insert(guid.clone(), NodeState::Gone);
    }
    engine
        .expect_changes(gone, Duration::from_secs(args.timeout))
        .await
        .map_err(|e| format!("after closing the {} streams: {e}", guids.len()))?;
    eprintln!(
        "nodes-pages: every test host gone {:?} after closing",
        closed.elapsed()
    );

    Ok(())
}

/// Check 28.
pub(crate) fn follow(args: &FollowArgs) -> std::process::ExitCode {
    verdict("nodes-follow", runtime().block_on(follow_check(args)))
}

async fn follow_check(args: &FollowArgs) -> Result<(), String> {
    let deadline = tokio::time::Instant::now() + Duration::from_secs(args.timeout);
    let child = guid_of(&socket_of(&args.child_run_dir))?;

    let mut watched = vec![(child.clone(), present(&child, 1))];
    if let Some(dir) = args.grandchild_run_dir.as_deref() {
        let grandchild = guid_of(&socket_of(dir))?;
        watched.push((grandchild, present(&child, 2)));
    }

    let mut engine = Engine::attach(&socket_of(&args.run_dir)).await?;
    let set = set_of(&engine.whole_set().await?)?;
    for (guid, expected) in &watched {
        expect_in_set(&set, guid, expected, "before the restart, host")?;
    }
    eprintln!("nodes-follow: every watched host present; restart the child now");

    // each watched host must go, then come back as it was
    let mut went: HashSet<String> = HashSet::new();
    let mut back: HashSet<String> = HashSet::new();
    while back.len() < watched.len() {
        let nodes: Nodes = engine.next_nodes(deadline).await.map_err(|e| {
            format!(
                "{e}; gone: {} of {}, back: {}",
                went.len(),
                watched.len(),
                back.len()
            )
        })?;

        for NodeChange {
            machine_guid,
            state,
        } in nodes.changes
        {
            let Some((_, expected)) = watched.iter().find(|(guid, _)| *guid == machine_guid) else {
                continue;
            };

            match state {
                NodeState::Gone => {
                    went.insert(machine_guid.clone());
                    back.remove(&machine_guid);
                    eprintln!("nodes-follow: {machine_guid} gone");
                }
                state if went.contains(&machine_guid) => {
                    if &state != expected {
                        return Err(format!(
                            "{machine_guid} came back as {state:?}, expected {expected:?}"
                        ));
                    }
                    back.insert(machine_guid.clone());
                    eprintln!("nodes-follow: {machine_guid} back");
                }
                state => {
                    return Err(format!(
                        "{machine_guid} changed to {state:?} without going first"
                    ));
                }
            }
        }
    }

    Ok(())
}
