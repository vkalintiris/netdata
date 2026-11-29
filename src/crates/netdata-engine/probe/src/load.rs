//! The scale load: many nodes in one process, each a link manager of its own
//! that dials the parent agent's port through the library's dial loop, as the
//! engine of a real child does, and dials again by itself when its link is
//! lost. Every node has a random machine GUID, the host name `load-<index>`
//! and the lab service for any caller.
//!
//! A node's link is up while its manager holds a dialled link: the setup
//! exchange is done and both lanes run.
//!
//! The failed dials by reason are counted from the manager's own log events
//! ("link dial failed", at warning for the first of a streak and at debug for
//! a repeat), which a layer of this process formats and counts; the library
//! has no counter of its own. Nothing of that layer is printed. Warnings go
//! to standard error.
//!
//! The control protocol is the engine's: one request line per connection,
//! answered with lines, then the process closes:
//!
//! - `status`: `nodes <started> of <total> up <n> closed <n> stalled <n> full-after-ms <ms|->`
//!   (`full-after-ms`: from the start of the process to the first moment
//!   every node was up), `links adopted <n> lost <n>` (the links the managers
//!   adopted and lost so far), `failed <reason> <n>` per reason of a failed
//!   dial (the library's text with spaces as hyphens), `failures <n>`, `end`;
//! - `wait <count> <seconds>`: waits until `count` nodes are up, answered
//!   with `up <n> <milliseconds>` or `timeout <n> <milliseconds>`;
//! - `echo-all <seconds> <all|free|stalled>`: one `Echo` on the link of every
//!   node that is up (`free`: only nodes with no stalled streams; `stalled`:
//!   only those, so each echo is a call beyond the eight a link allows), 128
//!   at a time, each with the given deadline; answered with
//!   `echo-all <called> ok <n> min <us> median <us> p99 <us> max <us>` (the
//!   latencies of the calls that answered, in microseconds, from the call to
//!   its reply), `outcome <name> <n>` per other outcome, `not-up <n>`, `end`;
//! - `stall <nodes> <streams> <size>`: on `nodes` more nodes that are up and
//!   not stalled, `streams` calls of the lab's `Count` stream each, asking for
//!   messages of `size` bytes without end and never reading them; answered
//!   with `stall <nodes> calls <started> failed <n>`, `outcome <name> <n>` per
//!   failure, `end`;
//! - `unstall`: drops every stalled stream, which cancels it; answered with
//!   `unstalled <nodes> <calls>`;
//! - `oversized <nodes> <size>`: on `nodes` nodes that are up and not
//!   stalled, one call of the lab's `Count` stream each, asking for messages
//!   of `size` bytes without end, read to its first item; answered with
//!   `oversized <called> refused <n>` (the first item was the link's refusal
//!   of a message larger than the part of a link, 64 MiB by default, which
//!   can never be admitted: `RESOURCE_EXHAUSTED`, read as
//!   `CallError::Service`), `outcome <name> <n>` per other first item
//!   (`message` when a message arrived, `ended` when the stream ended
//!   without one), `text <the status message of the first refusal, or ->`,
//!   `end`;
//! - `close <count>`: shuts down the managers of `count` nodes that are up
//!   and not stalled, which closes their links and stops their dialling;
//!   answered with `closed <n>`;
//! - `stop`: answered with `stopping`; every manager is shut down and the
//!   process exits.

use std::collections::BTreeMap;
use std::net::SocketAddr;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt};
use tracing_subscriber::Layer;
use tracing_subscriber::layer::SubscriberExt;
use tracing_subscriber::util::SubscriberInitExt;

use netdata_engine_link::lab::pb as lab;

const REQUEST_TIMEOUT: Duration = Duration::from_secs(2);
/// Calls in flight at one time for `echo-all`, as `Manager::each` allows.
const IN_FLIGHT: usize = 128;
/// How often the process looks whether every node is up.
const WATCH_EVERY: Duration = Duration::from_millis(100);
/// The time a stalled call has to start (its response headers to arrive).
const STALL_START: Duration = Duration::from_secs(10);
/// Messages a stalled `Count` call asks for: more than ever arrive.
const STALL_COUNT: u64 = u64::MAX;
/// The time an `oversized` call has, to its first item.
const OVERSIZED_WITHIN: Duration = Duration::from_secs(10);
/// After the managers are shut down, for their links to close.
const STOP_WAIT: Duration = Duration::from_secs(1);

#[derive(clap::Args)]
pub(crate) struct LoadArgs {
    /// The parent agent's web port, host:port, where every node dials.
    #[arg(long)]
    agent: SocketAddr,
    /// The stream API key every node gives.
    #[arg(long)]
    key: String,
    /// How many nodes.
    #[arg(long)]
    nodes: usize,
    /// Nodes started per second; 0 starts them all at once.
    #[arg(long, default_value_t = 0)]
    rate: u32,
    /// The directory of the control socket (`control.sock`). Keep it short: a
    /// UNIX socket path is limited to about 100 bytes.
    #[arg(long)]
    control: PathBuf,
    /// Worker threads of the process.
    #[arg(long, default_value_t = 4)]
    threads: usize,
}

/// Runs the load until SIGTERM, SIGINT or `stop`.
pub(crate) fn load(args: &LoadArgs) -> std::process::ExitCode {
    let counts = DialCounts::default();
    let stderr = tracing_subscriber::fmt::layer()
        .with_writer(std::io::stderr)
        .with_ansi(false)
        .with_filter(tracing_subscriber::filter::LevelFilter::WARN);
    // The repeats of a failed dial are at debug, so this layer sees debug.
    let counting = tracing_subscriber::fmt::layer()
        .with_writer(counts.clone())
        .with_ansi(false)
        .without_time()
        .with_target(false)
        .with_filter(tracing_subscriber::filter::Targets::new().with_target(
            "netdata_engine_link::manager",
            tracing_subscriber::filter::LevelFilter::DEBUG,
        ));
    tracing_subscriber::registry()
        .with(stderr)
        .with(counting)
        .init();

    let path = crate::engine::socket_path(&args.control);
    if path.as_os_str().len() > crate::engine::MAX_SOCKET_PATH {
        eprintln!(
            "the control socket path {} is longer than {} bytes",
            path.display(),
            crate::engine::MAX_SOCKET_PATH
        );
        return std::process::ExitCode::FAILURE;
    }

    let runtime = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(args.threads)
        .enable_all()
        .build()
        .expect("build the tokio runtime");

    let code = runtime.block_on(async move {
        // a socket left by a load that was killed
        let _ = std::fs::remove_file(&path);
        let listener = match tokio::net::UnixListener::bind(&path) {
            Ok(listener) => listener,
            Err(e) => {
                eprintln!("cannot listen on {}: {e}", path.display());
                return 1;
            }
        };

        let (stop, mut stopping) = tokio::sync::watch::channel(false);
        let load = Arc::new(Load {
            total: args.nodes,
            nodes: Mutex::new(Vec::with_capacity(args.nodes)),
            started: Instant::now(),
            counts,
            stalled: Mutex::new(BTreeMap::new()),
            full_after: Mutex::new(None),
            stop,
        });

        tokio::spawn(start_nodes(load.clone(), target(args), args.rate));
        tokio::spawn(watch_full(load.clone()));

        let mut terminate =
            tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate())
                .expect("install the SIGTERM handler");

        loop {
            tokio::select! {
                _ = terminate.recv() => break,
                _ = tokio::signal::ctrl_c() => break,
                _ = stopping.wait_for(|stop| *stop) => break,
                accepted = listener.accept() => match accepted {
                    Ok((stream, _)) => {
                        tokio::spawn(serve(stream, load.clone()));
                    }
                    Err(e) => {
                        eprintln!("control socket: {e}");
                        tokio::time::sleep(crate::engine::ACCEPT_RETRY).await;
                    }
                },
            }
        }

        load.shutdown();
        tokio::time::sleep(STOP_WAIT).await;
        let _ = std::fs::remove_file(&path);
        0
    });

    std::process::ExitCode::from(code)
}

fn target(args: &LoadArgs) -> netdata_engine_link::DialTarget {
    netdata_engine_link::DialTarget {
        address: args.agent,
        tls: netdata_engine_link::DialTls::Off,
        api_key: netdata_engine_link::ApiKey::new(args.key.clone()),
        expect: None,
    }
}

/// Makes the nodes, all at once or `rate` per second.
async fn start_nodes(load: Arc<Load>, target: netdata_engine_link::DialTarget, rate: u32) {
    let services = netdata_engine_link::lab::LabService::new().services();
    let spacing = match rate {
        0 => None,
        rate => Some(Duration::from_secs(1) / rate),
    };
    let first = tokio::time::Instant::now();

    for index in 0..load.total {
        let guid = match crate::parents::random_uuid() {
            Ok(guid) => guid,
            Err(e) => {
                eprintln!("node {index}: {e}");
                return;
            }
        };
        let local = netdata_engine_link::LocalNode {
            machine_guid: guid,
            hostname: format!("load-{index}"),
        };
        let manager = netdata_engine_link::Manager::new(
            local,
            services.clone(),
            Arc::new(netdata_engine_link::NoRoutes),
            netdata_engine_link::ManagerConfig::default(),
        );
        // The sender is dropped: the manager then keeps this target.
        let (_, targets) = tokio::sync::watch::channel(Some(target.clone()));
        manager.follow(targets);

        load.lock_nodes().push(Arc::new(LoadNode {
            manager: Mutex::new(Some(manager)),
        }));
        if let Some(spacing) = spacing {
            tokio::time::sleep_until(first + spacing * (index as u32 + 1)).await;
        }
    }
}

/// Records the first moment every node is up.
async fn watch_full(load: Arc<Load>) {
    loop {
        tokio::time::sleep(WATCH_EVERY).await;
        let nodes = load.snapshot();
        if nodes.len() < load.total {
            continue;
        }

        let mut up = 0;
        for node in &nodes {
            if node.parent().is_some() {
                up += 1;
            }
        }
        if load.note_up(nodes.len(), up) {
            return;
        }
    }
}

struct LoadNode {
    // None once `close` shut it down.
    manager: Mutex<Option<netdata_engine_link::Manager>>,
}

impl LoadNode {
    fn manager(&self) -> Option<netdata_engine_link::Manager> {
        self.manager
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
    }

    /// The parent's machine GUID while the node holds its dialled link.
    fn parent(&self) -> Option<String> {
        let manager = self.manager()?;
        for link in manager.links() {
            if link.direction == netdata_engine_link::Direction::Dialled {
                return Some(link.peer.machine_guid);
            }
        }
        None
    }

    fn close(&self) {
        let manager = self
            .manager
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .take();
        if let Some(manager) = manager {
            manager.shutdown();
        }
    }
}

type Stalled = Vec<tonic::codec::Streaming<lab::CountChunk>>;

struct Load {
    total: usize,
    nodes: Mutex<Vec<Arc<LoadNode>>>,
    started: Instant,
    counts: DialCounts,
    // The streams held unread, by node index.
    stalled: Mutex<BTreeMap<usize, Stalled>>,
    full_after: Mutex<Option<Duration>>,
    stop: tokio::sync::watch::Sender<bool>,
}

impl Load {
    fn lock_nodes(&self) -> std::sync::MutexGuard<'_, Vec<Arc<LoadNode>>> {
        self.nodes.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn lock_stalled(&self) -> std::sync::MutexGuard<'_, BTreeMap<usize, Stalled>> {
        self.stalled.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// The nodes made so far; a copy, so no lock is held while they are used.
    fn snapshot(&self) -> Vec<Arc<LoadNode>> {
        self.lock_nodes().clone()
    }

    fn up(&self) -> usize {
        let nodes = self.snapshot();
        let mut up = 0;
        for node in &nodes {
            if node.parent().is_some() {
                up += 1;
            }
        }
        self.note_up(nodes.len(), up);
        up
    }

    /// Records the first moment every node is up, whoever counts it first;
    /// true once it is recorded.
    fn note_up(&self, started: usize, up: usize) -> bool {
        let mut full_after = self.full_after.lock().unwrap_or_else(|e| e.into_inner());
        if full_after.is_none() && started == self.total && up == self.total {
            *full_after = Some(self.started.elapsed());
        }
        full_after.is_some()
    }

    fn shutdown(&self) {
        self.lock_stalled().clear();
        for node in self.snapshot() {
            node.close();
        }
    }
}

async fn serve(stream: tokio::net::UnixStream, load: Arc<Load>) {
    let (reader, mut writer) = stream.into_split();
    let mut reader = tokio::io::BufReader::new(reader.take(1024));
    let mut line = String::new();

    match tokio::time::timeout(REQUEST_TIMEOUT, reader.read_line(&mut line)).await {
        Ok(Ok(_)) => {}
        Ok(Err(_)) | Err(_) => return,
    }

    let reply = answer(line.trim(), &load).await;
    let _ = writer.write_all(reply.as_bytes()).await;
}

async fn answer(request: &str, load: &Arc<Load>) -> String {
    let words: Vec<&str> = request.split_whitespace().collect();

    match words.as_slice() {
        ["status"] => status(load),
        ["wait", count, seconds] => match (count.parse(), seconds.parse()) {
            (Ok(count), Ok(seconds)) => wait(load, count, Duration::from_secs(seconds)).await,
            _ => "error count and seconds must be numbers\n".to_string(),
        },
        ["echo-all", seconds, which] => {
            let which = match *which {
                "all" => Which::All,
                "free" => Which::Free,
                "stalled" => Which::Stalled,
                _ => return "error which must be all, free or stalled\n".to_string(),
            };
            match seconds.parse() {
                Ok(seconds) => echo_all(load, Duration::from_secs(seconds), which).await,
                Err(_) => "error the time must be a number of seconds\n".to_string(),
            }
        }
        ["stall", nodes, streams, size] => match (nodes.parse(), streams.parse(), size.parse()) {
            (Ok(nodes), Ok(streams), Ok(size)) => stall(load, nodes, streams, size).await,
            _ => "error nodes, streams and size must be numbers\n".to_string(),
        },
        ["oversized", nodes, size] => match (nodes.parse(), size.parse()) {
            (Ok(nodes), Ok(size)) => oversized(load, nodes, size).await,
            _ => "error nodes and size must be numbers\n".to_string(),
        },
        ["unstall"] => {
            let stalled = std::mem::take(&mut *load.lock_stalled());
            let mut calls = 0;
            for streams in stalled.values() {
                calls += streams.len();
            }
            format!("unstalled {} {calls}\n", stalled.len())
        }
        ["close", count] => match count.parse() {
            Ok(count) => close(load, count),
            Err(_) => "error the count must be a number\n".to_string(),
        },
        ["stop"] => {
            load.stop.send_replace(true);
            "stopping\n".to_string()
        }
        _ => "error unknown request\n".to_string(),
    }
}

fn status(load: &Load) -> String {
    let nodes = load.snapshot();
    let (mut up, mut closed) = (0, 0);
    for node in &nodes {
        match node.manager() {
            None => closed += 1,
            Some(_) if node.parent().is_some() => up += 1,
            Some(_) => {}
        }
    }
    load.note_up(nodes.len(), up);
    let stalled = load.lock_stalled().len();
    let full_after = match *load.full_after.lock().unwrap_or_else(|e| e.into_inner()) {
        Some(after) => after.as_millis().to_string(),
        None => "-".to_string(),
    };

    let mut reply = format!(
        "nodes {} of {} up {up} closed {closed} stalled {stalled} full-after-ms {full_after}\n",
        nodes.len(),
        load.total
    );
    let counts = load.counts.lock().clone();
    reply.push_str(&format!(
        "links adopted {} lost {}\n",
        counts.adopted, counts.lost
    ));
    let mut failures = 0;
    for (reason, n) in &counts.failed {
        reply.push_str(&format!("failed {} {n}\n", reason.replace(' ', "-")));
        failures += n;
    }
    reply.push_str(&format!("failures {failures}\nend\n"));
    reply
}

async fn wait(load: &Load, count: usize, within: Duration) -> String {
    let started = Instant::now();

    loop {
        let up = load.up();
        let millis = started.elapsed().as_millis();
        if up >= count {
            return format!("up {up} {millis}\n");
        }
        if started.elapsed() >= within {
            return format!("timeout {up} {millis}\n");
        }
        tokio::time::sleep(WATCH_EVERY).await;
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Which {
    All,
    Free,
    Stalled,
}

/// What one echo of `echo-all` gave.
enum Echoed {
    NotUp,
    Done(Result<Duration, netdata_engine_link::CallError>),
}

async fn echo_all(load: &Arc<Load>, within: Duration, which: Which) -> String {
    let nodes = load.snapshot();
    let stalled = load.lock_stalled().keys().copied().collect::<Vec<usize>>();

    let mut chosen = Vec::new();
    for (index, node) in nodes.into_iter().enumerate() {
        let is_stalled = stalled.binary_search(&index).is_ok();
        let wanted = match which {
            Which::All => true,
            Which::Free => !is_stalled,
            Which::Stalled => is_stalled,
        };
        if wanted {
            chosen.push(node);
        }
    }

    let places = Arc::new(tokio::sync::Semaphore::new(IN_FLIGHT));
    let mut calls = tokio::task::JoinSet::new();
    for node in chosen {
        let places = places.clone();
        calls.spawn(async move {
            let _place = places.acquire_owned().await;
            echo_node(&node, within).await
        });
    }

    let mut latencies = Vec::new();
    let mut outcomes = BTreeMap::new();
    let (mut called, mut not_up) = (0, 0);
    while let Some(done) = calls.join_next().await {
        match done {
            Ok(Echoed::NotUp) => not_up += 1,
            Ok(Echoed::Done(Ok(latency))) => {
                called += 1;
                latencies.push(latency);
            }
            Ok(Echoed::Done(Err(err))) => {
                called += 1;
                *outcomes
                    .entry(crate::engine::call_outcome(&err))
                    .or_insert(0) += 1;
            }
            Err(_) => *outcomes.entry("task-failed").or_insert(0) += 1,
        }
    }

    let mut reply = format!(
        "echo-all {called} ok {} {}\n",
        latencies.len(),
        crate::engine::latency_summary(&mut latencies)
    );
    for (name, n) in outcomes {
        reply.push_str(&format!("outcome {name} {n}\n"));
    }
    reply.push_str(&format!("not-up {not_up}\nend\n"));
    reply
}

/// One `Echo` to the parent, on the node's dialled link, within `within`.
async fn echo_node(node: &LoadNode, within: Duration) -> Echoed {
    let (Some(manager), Some(parent)) = (node.manager(), node.parent()) else {
        return Echoed::NotUp;
    };
    let channel = match manager.channel(&parent, Duration::ZERO).await {
        Ok(channel) => channel,
        Err(err) => return Echoed::Done(Err(err)),
    };

    let mut request = tonic::Request::new(lab::EchoRequest {
        payload: b"load".to_vec().into(),
        delay_ms: 0,
    });
    request.set_timeout(within);
    let started = Instant::now();
    let reply = tokio::time::timeout(
        within,
        lab::lab_client::LabClient::new(channel).echo(request),
    )
    .await;

    match reply {
        Ok(Ok(_)) => Echoed::Done(Ok(started.elapsed())),
        Ok(Err(status)) => Echoed::Done(Err(netdata_engine_link::CallError::from(status))),
        Err(_) => Echoed::Done(Err(netdata_engine_link::CallError::DeadlineExceeded)),
    }
}

async fn stall(load: &Arc<Load>, count: usize, streams: usize, size: u32) -> String {
    let nodes = load.snapshot();
    let mut chosen = Vec::new();
    {
        let stalled = load.lock_stalled();
        for (index, node) in nodes.into_iter().enumerate() {
            if chosen.len() == count {
                break;
            }
            if !stalled.contains_key(&index) && node.parent().is_some() {
                chosen.push((index, node));
            }
        }
    }

    let mut starts = tokio::task::JoinSet::new();
    for (index, node) in chosen {
        starts.spawn(async move { (index, stall_node(&node, streams, size).await) });
    }

    let (mut nodes_stalled, mut started) = (0, 0);
    let mut outcomes = BTreeMap::new();
    while let Some(done) = starts.join_next().await {
        let Ok((index, calls)) = done else {
            *outcomes.entry("task-failed").or_insert(0) += 1;
            continue;
        };

        let mut held = Vec::new();
        for call in calls {
            match call {
                Ok(stream) => held.push(stream),
                Err(err) => {
                    *outcomes
                        .entry(crate::engine::call_outcome(&err))
                        .or_insert(0) += 1
                }
            }
        }
        started += held.len();
        if !held.is_empty() {
            nodes_stalled += 1;
            load.lock_stalled().insert(index, held);
        }
    }

    let mut failed = 0;
    for n in outcomes.values() {
        failed += n;
    }
    let mut reply = format!("stall {nodes_stalled} calls {started} failed {failed}\n");
    for (name, n) in outcomes {
        reply.push_str(&format!("outcome {name} {n}\n"));
    }
    reply.push_str("end\n");
    reply
}

/// Starts `streams` `Count` calls on the node's dialled link and returns
/// their response streams, unread.
async fn stall_node(
    node: &LoadNode,
    streams: usize,
    size: u32,
) -> Vec<Result<tonic::codec::Streaming<lab::CountChunk>, netdata_engine_link::CallError>> {
    let mut calls = Vec::with_capacity(streams);
    let (Some(manager), Some(parent)) = (node.manager(), node.parent()) else {
        calls.push(Err(netdata_engine_link::CallError::Unreachable));
        return calls;
    };
    let channel = match manager.channel(&parent, Duration::ZERO).await {
        Ok(channel) => channel,
        Err(err) => {
            calls.push(Err(err));
            return calls;
        }
    };

    for _ in 0..streams {
        let request = lab::CountRequest {
            count: STALL_COUNT,
            size,
            pause_ms: 0,
        };
        let mut client = lab::lab_client::LabClient::new(channel.clone());
        let call = match tokio::time::timeout(STALL_START, client.count(request)).await {
            Ok(Ok(response)) => Ok(response.into_inner()),
            Ok(Err(status)) => Err(netdata_engine_link::CallError::from(status)),
            Err(_) => Err(netdata_engine_link::CallError::DeadlineExceeded),
        };
        calls.push(call);
    }
    calls
}

async fn oversized(load: &Arc<Load>, count: usize, size: u32) -> String {
    let nodes = load.snapshot();
    let mut chosen = Vec::new();
    {
        let stalled = load.lock_stalled();
        for (index, node) in nodes.into_iter().enumerate() {
            if chosen.len() == count {
                break;
            }
            if !stalled.contains_key(&index) && node.parent().is_some() {
                chosen.push(node);
            }
        }
    }

    let mut calls = tokio::task::JoinSet::new();
    for node in chosen {
        calls.spawn(async move { first_item(&node, size).await });
    }

    let (mut called, mut refused) = (0, 0);
    let mut outcomes = BTreeMap::new();
    let mut text = None;
    while let Some(done) = calls.join_next().await {
        called += 1;
        let outcome = match done {
            Ok(Ok(true)) => "message",
            Ok(Ok(false)) => "ended",
            Ok(Err(netdata_engine_link::CallError::Service(status)))
                if status.code() == tonic::Code::ResourceExhausted =>
            {
                refused += 1;
                text.get_or_insert_with(|| status.message().to_owned());
                continue;
            }
            Ok(Err(err)) => crate::engine::call_outcome(&err),
            Err(_) => "task-failed",
        };
        *outcomes.entry(outcome).or_insert(0) += 1;
    }

    let mut reply = format!("oversized {called} refused {refused}\n");
    for (name, n) in outcomes {
        reply.push_str(&format!("outcome {name} {n}\n"));
    }
    let text = text.unwrap_or_else(|| "-".to_string());
    reply.push_str(&format!("text {text}\nend\n"));
    reply
}

/// One `Count` call on the node's dialled link, asking for messages of
/// `size` bytes without end, read to its first item: true when it is a
/// message, false when the stream ended without one.
async fn first_item(node: &LoadNode, size: u32) -> Result<bool, netdata_engine_link::CallError> {
    let (Some(manager), Some(parent)) = (node.manager(), node.parent()) else {
        return Err(netdata_engine_link::CallError::Unreachable);
    };
    let channel = manager.channel(&parent, Duration::ZERO).await?;

    let mut request = tonic::Request::new(lab::CountRequest {
        count: STALL_COUNT,
        size,
        pause_ms: 0,
    });
    request.set_timeout(OVERSIZED_WITHIN);
    // A message that fits the part arrives whole, also above tonic's own
    // limit.
    let mut client = lab::lab_client::LabClient::new(channel).max_decoding_message_size(usize::MAX);
    let read = async {
        let mut stream = client.count(request).await?.into_inner();
        let first = stream.message().await?;
        Ok::<bool, tonic::Status>(first.is_some())
    };

    match tokio::time::timeout(OVERSIZED_WITHIN, read).await {
        Ok(Ok(first)) => Ok(first),
        Ok(Err(status)) => Err(netdata_engine_link::CallError::from(status)),
        Err(_) => Err(netdata_engine_link::CallError::DeadlineExceeded),
    }
}

fn close(load: &Load, count: usize) -> String {
    let stalled = load.lock_stalled().keys().copied().collect::<Vec<usize>>();
    let mut closed = 0;

    for (index, node) in load.snapshot().into_iter().enumerate() {
        if closed == count {
            break;
        }
        if stalled.binary_search(&index).is_err() && node.parent().is_some() {
            node.close();
            closed += 1;
        }
    }
    format!("closed {closed}\n")
}

/// The dial loop's events, counted from the lines a formatting layer writes
/// for them: each event is one write.
#[derive(Clone, Default)]
struct DialCounts {
    counts: Arc<Mutex<Counts>>,
}

#[derive(Clone, Default)]
struct Counts {
    // By the reason the library names.
    failed: BTreeMap<String, u64>,
    adopted: u64,
    lost: u64,
}

impl DialCounts {
    fn lock(&self) -> std::sync::MutexGuard<'_, Counts> {
        self.counts.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn record(&self, line: &str) {
        let mut counts = self.lock();

        if line.contains("link dial failed") {
            let reason = match line.split_once("reason=\"") {
                Some((_, rest)) => rest.split('"').next().unwrap_or("unknown"),
                None => "unknown",
            };
            *counts.failed.entry(reason.to_string()).or_insert(0) += 1;
        } else if line.contains("link adopted") {
            counts.adopted += 1;
        } else if line.contains("link lost") {
            counts.lost += 1;
        }
    }
}

impl<'a> tracing_subscriber::fmt::MakeWriter<'a> for DialCounts {
    type Writer = DialCounter;

    fn make_writer(&'a self) -> DialCounter {
        DialCounter(self.clone())
    }
}

/// The writer of one event's line.
struct DialCounter(DialCounts);

impl std::io::Write for DialCounter {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        self.0.record(&String::from_utf8_lossy(buf));
        Ok(buf.len())
    }

    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}
