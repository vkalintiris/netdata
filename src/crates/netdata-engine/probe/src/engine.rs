//! The probe as an engine: a node (`netdata-engine-rt`) serving the lab
//! service (to any caller) and the census (to callers above; versions 1 and
//! 2, or version 1 only), with a control socket through which the checks ask
//! it for its links and its table of hosts, make it call a node, and ask for
//! the census of its subtree. Also the client side of that socket.
//!
//! The control protocol is one request line per connection, answered with
//! lines, then the engine closes:
//!
//! - `identity`: `node <machine guid> <hostname>`, or `none` before the
//!   first attachment;
//! - `links`: `link <machine guid> <accepted|dialled> <since> <hostname>` per
//!   link, then `end`; `since` is in microseconds from the engine's start and
//!   names a link: a new link has a new value;
//! - `hosts`: `host <machine guid> <via> <hops>` per host of the node's table
//!   of received hosts, sorted by machine GUID, then `end`; `via` is `-` when
//!   the sender did not name itself;
//! - `echo <machine guid>`: one `Echo` call to that node (a neighbour, or a
//!   node below reached through the table), answered with
//!   `ok <caller guid> <child|parent> <request id> <origin> <passed|direct> <caller hostname>`
//!   as the node's handler saw it (the caller is its neighbour; the origin is
//!   where the call started), or `error <reason>`;
//! - `count <machine guid> <count> <size>`: one `Count` call to that node,
//!   asking for `count` messages of `size` bytes, answered with
//!   `ok <messages> <bytes> <complete|incomplete> <in-order|out-of-order> <milliseconds>`
//!   once the stream ended (complete: exactly `count` messages arrived;
//!   in order: message `i` carried sequence number `i`), or
//!   `error <messages> <bytes> <reason>` with what had arrived;
//! - `census <seconds>`: the engine's own census of its subtree
//!   (`CensusService::subtree`: nobody asked before, the given time, its
//!   newest version), answered with
//!   `entry <machine guid> <outcome> <reported by> <version> <hostname>` per
//!   entry, in the census's order, then `end <milliseconds>`; the outcome is
//!   `answered`, `unreachable`, `link-lost`, `refused`, `deadline`,
//!   `cancelled`, `unimplemented` or `service-error`, and the hostname `-`
//!   when the entry has none; or `error <reason>`;
//! - `call <machine guid> <seconds>`: one `Echo` call to that node through
//!   `Manager::call`, marked `Repeat::Safe`, within the given time, answered
//!   with `ok <milliseconds> ...` followed by what `echo` prints after `ok`,
//!   or `error <milliseconds> <reason>`;
//! - `each <seconds>`: one `Echo` to every node that dialled this engine (its
//!   accepted links) through `Manager::each`, marked `Repeat::Safe`, within
//!   the given time, answered with
//!   `each <nodes> ok <n> min <us> median <us> p99 <us> max <us> ms <total>`
//!   (the latencies of the calls that answered, in microseconds, each from
//!   the start of its last attempt to its reply; the total in milliseconds),
//!   `outcome <name> <n>` per other outcome, then `end`;
//! - `take <links> <streams> <size>`: on `links` accepted links, `streams`
//!   calls of the lab's `Count` stream each, asking for messages of `size`
//!   bytes without end; each call reads its first message and then holds it
//!   and its stream unread, so the message stays charged to the engine's
//!   account and later ones are not read. Answered 10 s after the calls
//!   started with `take <links> calls <started> first <n> waiting <n> failed <n>`
//!   (`first`: the calls that hold their first message; `waiting`: those
//!   still waiting for it), `outcome <name> <n>` per failure, then `end`;
//! - `untake`: drops every call of `take`, which cancels it; answered with
//!   `untaken <calls>`.
//!
//! SIGUSR1 makes the engine write one line to standard error:
//! `usr1 links <accepted links> each <nodes> ok <n> ms <total>`, then
//! ` outcome <name> <n>` per other outcome of one `Manager::each` echo to its
//! accepted links within 5 s, or `usr1 not-attached`. An engine at its limit
//! of open files cannot accept a control connection, and the scale check must
//! still be able to ask it what it holds.
//!
//! A reason is the text of `netdata_engine_link::CallError`. The client
//! waits for the answer of a request that names a time (`census`, `call`,
//! `each`, and the load's `wait` and `echo-all`) as long as that time plus a
//! margin.

use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt};

use netdata_engine_link::lab::pb as lab;

const CONTROL_SOCKET: &str = "control.sock";
/// A UNIX socket path longer than this is cut silently by some systems.
pub(crate) const MAX_SOCKET_PATH: usize = 100;
const REQUEST_TIMEOUT: Duration = Duration::from_secs(2);
const CHANNEL_WAIT: Duration = Duration::from_secs(2);
const ECHO_DEADLINE: Duration = Duration::from_secs(5);
const COUNT_DEADLINE: Duration = Duration::from_secs(60);
const REPLY_TIMEOUT: Duration = Duration::from_secs(10);
/// Beyond the time a request names, for its answer to arrive.
const REPLY_MARGIN: Duration = Duration::from_secs(5);
/// The load's `stall` starts every call within 10 s, its `oversized` reads
/// the first item of every call within 10 s, and the engine's `take` answers
/// 10 s after its calls started.
const STALL_REPLY_TIMEOUT: Duration = Duration::from_secs(30);
const STOP_WAIT: Duration = Duration::from_secs(5);
/// After a failed accept on a control socket, so that a process at its limit
/// of open files does not spin and fill its log.
pub(crate) const ACCEPT_RETRY: Duration = Duration::from_millis(100);
/// After the calls of `take` started, for the first messages that have room
/// to arrive.
const TAKE_SETTLE: Duration = Duration::from_secs(10);
/// The time of the `Manager::each` that SIGUSR1 starts.
const USR1_EACH: Duration = Duration::from_secs(5);

#[derive(clap::Args)]
pub(crate) struct EngineArgs {
    #[command(flatten)]
    target: crate::Target,
    /// The directory of the control socket (`control.sock`). Keep it short: a
    /// UNIX socket path is limited to about 100 bytes.
    #[arg(long)]
    control: PathBuf,
    /// The engine's name in the agent's logs.
    #[arg(long, default_value = "probe-engine")]
    name: String,
    /// Serve version 1 of the census only; by default the engine has versions 1 and 2.
    #[arg(long)]
    census_v1_only: bool,
    /// The bytes of the engine's account for large received messages
    /// (`ManagerConfig::message_account`); the library's value when absent.
    /// For checks that need an account other than the default.
    #[arg(long)]
    message_account: Option<usize>,
    /// The bytes of a link's part of the account (`LinkConfig::message_part`);
    /// the library's value when absent. A small part makes a refused message
    /// cheap: the sending engine builds the whole message before it refuses it.
    #[arg(long)]
    message_part: Option<usize>,
}

#[derive(clap::Args)]
pub(crate) struct ControlArgs {
    /// The directory of the engine's control socket.
    #[arg(long)]
    control: PathBuf,
    /// The request: identity, links, hosts, echo <machine guid>, count <machine guid> <count> <size>,
    /// census <seconds>, call <machine guid> <seconds>, each <seconds>, take <links> <streams> <size>
    /// or untake; for the load: status,
    /// wait <count> <seconds>, echo-all <seconds> <all|free|stalled>, stall <nodes> <streams> <size>,
    /// unstall, oversized <nodes> <size>, close <count> or stop.
    #[arg(required = true, num_args = 1..)]
    request: Vec<String>,
}

pub(crate) fn socket_path(dir: &Path) -> PathBuf {
    dir.join(CONTROL_SOCKET)
}

/// Runs the engine until SIGTERM or SIGINT, or until the node stops.
pub(crate) fn engine(args: &EngineArgs) -> std::process::ExitCode {
    tracing_subscriber::fmt()
        .with_writer(std::io::stderr)
        .with_ansi(false)
        .init();

    let path = socket_path(&args.control);
    if path.as_os_str().len() > MAX_SOCKET_PATH {
        eprintln!(
            "the control socket path {} is longer than {MAX_SOCKET_PATH} bytes",
            path.display()
        );
        return std::process::ExitCode::FAILURE;
    }

    let mut manager = netdata_engine_link::ManagerConfig::default();
    if let Some(account) = args.message_account {
        manager.message_account = account;
    }
    if let Some(part) = args.message_part {
        manager.link.message_part = part;
    }
    // Manager::new panics on this; say it here instead.
    if manager.link.message_part > manager.message_account {
        eprintln!(
            "the part of a link ({} bytes) is larger than the account ({} bytes)",
            manager.link.message_part, manager.message_account
        );
        return std::process::ExitCode::FAILURE;
    }

    let runtime = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .enable_all()
        .build()
        .expect("build the tokio runtime");

    let code = runtime.block_on(async move {
        // a socket left by an engine that was killed
        let _ = std::fs::remove_file(&path);
        let listener = match tokio::net::UnixListener::bind(&path) {
            Ok(listener) => listener,
            Err(e) => {
                eprintln!("cannot listen on {}: {e}", path.display());
                return 1;
            }
        };

        let start = Instant::now();
        let config = netdata_engine_rt::NodeConfig {
            socket: args.target.socket(),
            name: args.name.clone(),
            manager,
        };
        let newest = match args.census_v1_only {
            true => netdata_engine_link::census::Version::V1,
            false => netdata_engine_link::census::Version::V2,
        };
        let census = netdata_engine_link::census::CensusService::new(newest);
        let services = census.add_to(netdata_engine_link::lab::LabService::new().services());
        let node = netdata_engine_rt::Node::spawn(config, services);
        let taken = Taken::default();

        let mut terminate =
            tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate())
                .expect("install the SIGTERM handler");

        let mut usr1 =
            tokio::signal::unix::signal(tokio::signal::unix::SignalKind::user_defined1())
                .expect("install the SIGUSR1 handler");

        let code = loop {
            tokio::select! {
                _ = terminate.recv() => break 0,
                _ = tokio::signal::ctrl_c() => break 0,
                reason = node.stopped() => {
                    eprintln!("the node stopped: {reason}");
                    break 1;
                }
                _ = usr1.recv() => {
                    tokio::spawn(usr1_report(node.clone()));
                }
                accepted = listener.accept() => match accepted {
                    Ok((stream, _)) => {
                        tokio::spawn(serve(stream, node.clone(), census.clone(), taken.clone(), start));
                    }
                    Err(e) => {
                        eprintln!("control socket: {e}");
                        tokio::time::sleep(ACCEPT_RETRY).await;
                    }
                },
            }
        };

        taken.drop_all();
        node.shutdown();
        if tokio::time::timeout(STOP_WAIT, node.stopped())
            .await
            .is_err()
        {
            eprintln!("the node did not stop within {STOP_WAIT:?}");
        }
        let _ = std::fs::remove_file(&path);
        code
    });

    std::process::ExitCode::from(code)
}

async fn serve(
    stream: tokio::net::UnixStream,
    node: netdata_engine_rt::Node,
    census: netdata_engine_link::census::CensusService,
    taken: Taken,
    start: Instant,
) {
    let (reader, mut writer) = stream.into_split();
    let mut reader = tokio::io::BufReader::new(reader.take(1024));
    let mut line = String::new();

    match tokio::time::timeout(REQUEST_TIMEOUT, reader.read_line(&mut line)).await {
        Ok(Ok(_)) => {}
        Ok(Err(_)) | Err(_) => return,
    }

    let reply = answer(line.trim(), &node, &census, &taken, start).await;
    let _ = writer.write_all(reply.as_bytes()).await;
}

async fn answer(
    request: &str,
    node: &netdata_engine_rt::Node,
    census: &netdata_engine_link::census::CensusService,
    taken: &Taken,
    start: Instant,
) -> String {
    let words: Vec<&str> = request.split_whitespace().collect();

    match words.as_slice() {
        ["identity"] => match node.local() {
            Some(local) => format!("node {} {}\n", local.machine_guid, local.hostname),
            None => "none\n".to_string(),
        },
        ["links"] => {
            let mut reply = String::new();
            if let Some(manager) = node.manager() {
                for link in manager.links() {
                    let direction = match link.direction {
                        netdata_engine_link::Direction::Accepted => "accepted",
                        netdata_engine_link::Direction::Dialled => "dialled",
                    };
                    let since = link.since.saturating_duration_since(start).as_micros();
                    reply.push_str(&format!(
                        "link {} {direction} {since} {}\n",
                        link.peer.machine_guid, link.peer.hostname
                    ));
                }
            }
            reply.push_str("end\n");
            reply
        }
        ["hosts"] => {
            let mut reply = String::new();
            for host in node.hosts() {
                let via = host.via.as_deref().unwrap_or("-");
                reply.push_str(&format!("host {} {via} {}\n", host.machine_guid, host.hops));
            }
            reply.push_str("end\n");
            reply
        }
        ["echo", peer] => echo(node, peer).await,
        ["count", peer, count, size] => match (count.parse(), size.parse()) {
            (Ok(count), Ok(size)) => count_from(node, peer, count, size).await,
            _ => "error 0 0 count and size must be numbers\n".to_string(),
        },
        ["census", seconds] => match seconds.parse() {
            Ok(seconds) => census_of(node, census, Duration::from_secs(seconds)).await,
            Err(_) => "error the time must be a number of seconds\n".to_string(),
        },
        ["call", peer, seconds] => match seconds.parse() {
            Ok(seconds) => call(node, peer, Duration::from_secs(seconds)).await,
            Err(_) => "error 0 the time must be a number of seconds\n".to_string(),
        },
        ["each", seconds] => match seconds.parse() {
            Ok(seconds) => each(node, Duration::from_secs(seconds)).await,
            Err(_) => "error the time must be a number of seconds\n".to_string(),
        },
        ["take", links, streams, size] => match (links.parse(), streams.parse(), size.parse()) {
            (Ok(links), Ok(streams), Ok(size)) => take(node, taken, links, streams, size).await,
            _ => "error links, streams and size must be numbers\n".to_string(),
        },
        ["untake"] => format!("untaken {}\n", taken.drop_all()),
        _ => "error unknown request\n".to_string(),
    }
}

/// What the `Echo` handler saw, as `echo` and `call` print it after `ok`.
fn echoed(reply: lab::EchoReply) -> String {
    let caller = reply.caller.unwrap_or_default();
    let direction = match lab::caller::Direction::try_from(caller.direction) {
        Ok(lab::caller::Direction::Child) => "child",
        Ok(lab::caller::Direction::Parent) => "parent",
        _ => "unknown",
    };
    let passed = match caller.passed {
        true => "passed",
        false => "direct",
    };
    format!(
        "{} {direction} {} {} {passed} {}",
        caller.machine_guid, reply.request_id, caller.origin, caller.hostname
    )
}

async fn census_of(
    node: &netdata_engine_rt::Node,
    census: &netdata_engine_link::census::CensusService,
    within: Duration,
) -> String {
    let Some(manager) = node.manager() else {
        return "error the engine has not attached yet\n".to_string();
    };

    let started = Instant::now();
    let Some(entries) = census.subtree(&manager, &[], within, census.newest()).await else {
        return "error the engine's manager is gone\n".to_string();
    };
    let millis = started.elapsed().as_millis();

    let mut reply = String::new();
    for entry in entries {
        let hostname = match entry.hostname.as_str() {
            "" => "-",
            hostname => hostname,
        };
        reply.push_str(&format!(
            "entry {} {} {} {} {hostname}\n",
            entry.machine_guid,
            outcome_word(entry.outcome),
            entry.reported_by,
            entry.version
        ));
    }
    reply.push_str(&format!("end {millis}\n"));
    reply
}

fn outcome_word(outcome: i32) -> &'static str {
    use netdata_engine_link::census::v2::Outcome;

    match Outcome::try_from(outcome) {
        Ok(Outcome::Answered) => "answered",
        Ok(Outcome::Unreachable) => "unreachable",
        Ok(Outcome::LinkLost) => "link-lost",
        Ok(Outcome::Refused) => "refused",
        Ok(Outcome::Deadline) => "deadline",
        Ok(Outcome::Cancelled) => "cancelled",
        Ok(Outcome::Unimplemented) => "unimplemented",
        Ok(Outcome::ServiceError) => "service-error",
        // never made by the census; a check that meets it fails on the word
        Ok(Outcome::Unspecified) | Err(_) => "unspecified",
    }
}

async fn call(node: &netdata_engine_rt::Node, peer: &str, within: Duration) -> String {
    let Some(manager) = node.manager() else {
        return "error 0 the engine has not attached yet\n".to_string();
    };

    let started = Instant::now();
    let outcome = manager
        .call(
            peer,
            within,
            netdata_engine_link::Repeat::Safe,
            |channel| async move {
                let request = lab::EchoRequest {
                    payload: b"probe".to_vec().into(),
                    delay_ms: 0,
                };
                lab::lab_client::LabClient::new(channel).echo(request).await
            },
        )
        .await;
    let millis = started.elapsed().as_millis();

    match outcome {
        Ok(reply) => format!("ok {millis} {}\n", echoed(reply.into_inner())),
        Err(e) => format!("error {millis} {e}\n"),
    }
}

/// The word of a call's outcome in the control answers.
pub(crate) fn call_outcome(err: &netdata_engine_link::CallError) -> &'static str {
    match err {
        netdata_engine_link::CallError::LinkLost => "link-lost",
        netdata_engine_link::CallError::Unreachable => "unreachable",
        netdata_engine_link::CallError::Refused(_) => "refused",
        netdata_engine_link::CallError::DeadlineExceeded => "deadline",
        netdata_engine_link::CallError::Cancelled => "cancelled",
        netdata_engine_link::CallError::Unimplemented => "unimplemented",
        netdata_engine_link::CallError::Service(_) => "service-error",
    }
}

/// `min <us> median <us> p99 <us> max <us>`, by the nearest rank; `-` for
/// each when there is none.
pub(crate) fn latency_summary(latencies: &mut [Duration]) -> String {
    if latencies.is_empty() {
        return "min - median - p99 - max -".to_string();
    }
    latencies.sort();

    let rank = |fraction: f64| {
        let rank = (fraction * latencies.len() as f64).ceil() as usize;
        latencies[rank.clamp(1, latencies.len()) - 1].as_micros()
    };
    format!(
        "min {} median {} p99 {} max {}",
        latencies[0].as_micros(),
        rank(0.5),
        rank(0.99),
        latencies[latencies.len() - 1].as_micros()
    )
}

/// The outcomes of one `Echo` to every node that dialled this engine.
struct EachOutcomes {
    nodes: usize,
    latencies: Vec<Duration>,
    failed: std::collections::BTreeMap<&'static str, usize>,
    millis: u128,
}

/// One `Echo` to every node that dialled this engine, through `Manager::each`.
async fn each_outcomes(manager: &netdata_engine_link::Manager, within: Duration) -> EachOutcomes {
    let mut nodes = Vec::new();
    for link in manager.links() {
        if link.direction == netdata_engine_link::Direction::Accepted {
            nodes.push(link.peer.machine_guid);
        }
    }

    let started = Instant::now();
    let outcomes = manager
        .each(
            &nodes,
            within,
            netdata_engine_link::Repeat::Safe,
            |_, channel| async move {
                let request = lab::EchoRequest {
                    payload: b"probe".to_vec().into(),
                    delay_ms: 0,
                };
                let attempt = Instant::now();
                lab::lab_client::LabClient::new(channel)
                    .echo(request)
                    .await
                    .map(|_| attempt.elapsed())
            },
        )
        .await;
    let millis = started.elapsed().as_millis();

    let mut latencies = Vec::new();
    let mut failed = std::collections::BTreeMap::new();
    for outcome in outcomes {
        match outcome {
            Ok(latency) => latencies.push(latency),
            Err(err) => *failed.entry(call_outcome(&err)).or_insert(0) += 1,
        }
    }

    EachOutcomes {
        nodes: nodes.len(),
        latencies,
        failed,
        millis,
    }
}

async fn each(node: &netdata_engine_rt::Node, within: Duration) -> String {
    let Some(manager) = node.manager() else {
        return "error the engine has not attached yet\n".to_string();
    };
    let mut each = each_outcomes(&manager, within).await;

    let mut reply = format!(
        "each {} ok {} {} ms {}\n",
        each.nodes,
        each.latencies.len(),
        latency_summary(&mut each.latencies),
        each.millis
    );
    for (name, n) in each.failed {
        reply.push_str(&format!("outcome {name} {n}\n"));
    }
    reply.push_str("end\n");
    reply
}

/// The answer to SIGUSR1: one line on standard error, which opens no
/// descriptor.
async fn usr1_report(node: netdata_engine_rt::Node) {
    let Some(manager) = node.manager() else {
        eprintln!("usr1 not-attached");
        return;
    };
    let each = each_outcomes(&manager, USR1_EACH).await;

    // the links that `each` called are the accepted links, as `links` counts them
    let mut line = format!(
        "usr1 links {} each {} ok {} ms {}",
        each.nodes,
        each.nodes,
        each.latencies.len(),
        each.millis
    );
    for (name, n) in each.failed {
        line.push_str(&format!(" outcome {name} {n}"));
    }
    eprintln!("{line}");
}

async fn echo(node: &netdata_engine_rt::Node, peer: &str) -> String {
    let Some(manager) = node.manager() else {
        return "error the engine has not attached yet\n".to_string();
    };
    let channel = match manager.channel(peer, CHANNEL_WAIT).await {
        Ok(channel) => channel,
        Err(e) => return format!("error {e}\n"),
    };

    let mut client = lab::lab_client::LabClient::new(channel);
    let mut request = tonic::Request::new(lab::EchoRequest {
        payload: b"probe".to_vec().into(),
        delay_ms: 0,
    });
    request.set_timeout(ECHO_DEADLINE);

    match client.echo(request).await {
        Ok(reply) => format!("ok {}\n", echoed(reply.into_inner())),
        Err(status) => format!("error {}\n", netdata_engine_link::CallError::from(status)),
    }
}

async fn count_from(node: &netdata_engine_rt::Node, peer: &str, count: u64, size: u32) -> String {
    let Some(manager) = node.manager() else {
        return "error 0 0 the engine has not attached yet\n".to_string();
    };
    let channel = match manager.channel(peer, CHANNEL_WAIT).await {
        Ok(channel) => channel,
        Err(e) => return format!("error 0 0 {e}\n"),
    };

    let started = Instant::now();
    let mut client = lab::lab_client::LabClient::new(channel);
    let mut request = tonic::Request::new(lab::CountRequest {
        count,
        size,
        pause_ms: 0,
    });
    request.set_timeout(COUNT_DEADLINE);

    let mut stream = match client.count(request).await {
        Ok(response) => response.into_inner(),
        Err(status) => {
            return format!(
                "error 0 0 {}\n",
                netdata_engine_link::CallError::from(status)
            );
        }
    };

    let (mut messages, mut bytes, mut in_order) = (0u64, 0u64, true);
    loop {
        match stream.message().await {
            Ok(Some(chunk)) => {
                if chunk.seq != messages {
                    in_order = false;
                }
                messages += 1;
                bytes += chunk.payload.len() as u64;
            }
            Ok(None) => break,
            Err(status) => {
                return format!(
                    "error {messages} {bytes} {}\n",
                    netdata_engine_link::CallError::from(status)
                );
            }
        }
    }

    let complete = match messages == count {
        true => "complete",
        false => "incomplete",
    };
    let order = match in_order {
        true => "in-order",
        false => "out-of-order",
    };
    format!(
        "ok {messages} {bytes} {complete} {order} {}\n",
        started.elapsed().as_millis()
    )
}

/// The calls of `take`, each a task that holds its first message and its
/// stream until it is aborted.
#[derive(Clone, Default)]
struct Taken {
    calls: Arc<Mutex<Vec<tokio::task::JoinHandle<()>>>>,
}

impl Taken {
    fn lock(&self) -> std::sync::MutexGuard<'_, Vec<tokio::task::JoinHandle<()>>> {
        self.calls.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Aborts every call, which drops its stream and cancels it; the number
    /// of calls.
    fn drop_all(&self) -> usize {
        let calls = std::mem::take(&mut *self.lock());
        for call in &calls {
            call.abort();
        }
        calls.len()
    }
}

async fn take(
    node: &netdata_engine_rt::Node,
    taken: &Taken,
    links: usize,
    streams: usize,
    size: u32,
) -> String {
    let Some(manager) = node.manager() else {
        return "error the engine has not attached yet\n".to_string();
    };
    let mut peers = Vec::new();
    for link in manager.links() {
        if peers.len() == links {
            break;
        }
        if link.direction == netdata_engine_link::Direction::Accepted {
            peers.push(link.peer.machine_guid);
        }
    }

    let first = Arc::new(AtomicUsize::new(0));
    let (failures, mut failed) = tokio::sync::mpsc::unbounded_channel();
    let mut outcomes = std::collections::BTreeMap::new();
    let mut calls = Vec::new();
    for peer in &peers {
        let channel = match manager.channel(peer, CHANNEL_WAIT).await {
            Ok(channel) => channel,
            Err(e) => {
                *outcomes.entry(call_outcome(&e)).or_insert(0) += streams;
                continue;
            }
        };
        for _ in 0..streams {
            // A message that fits the part arrives whole, also above tonic's
            // own limit.
            let client = lab::lab_client::LabClient::new(channel.clone())
                .max_decoding_message_size(usize::MAX);
            calls.push(tokio::spawn(hold_first(
                client,
                size,
                first.clone(),
                failures.clone(),
            )));
        }
    }
    drop(failures);
    let started = calls.len();
    taken.lock().extend(calls);

    tokio::time::sleep(TAKE_SETTLE).await;
    while let Ok(outcome) = failed.try_recv() {
        *outcomes.entry(outcome).or_insert(0) += 1;
    }

    let first = first.load(Ordering::SeqCst);
    let mut failed = 0;
    for n in outcomes.values() {
        failed += n;
    }
    let waiting = started.saturating_sub(first + failed);
    let mut reply = format!(
        "take {} calls {started} first {first} waiting {waiting} failed {failed}\n",
        peers.len()
    );
    for (name, n) in outcomes {
        reply.push_str(&format!("outcome {name} {n}\n"));
    }
    reply.push_str("end\n");
    reply
}

/// One `Count` call: reads its first message, then holds it and the stream
/// unread until the task is aborted. A failure is sent as its outcome word.
async fn hold_first(
    mut client: lab::lab_client::LabClient<netdata_engine_link::LinkChannel>,
    size: u32,
    first: Arc<AtomicUsize>,
    failures: tokio::sync::mpsc::UnboundedSender<&'static str>,
) {
    let request = lab::CountRequest {
        count: u64::MAX,
        size,
        pause_ms: 0,
    };
    let mut stream = match client.count(request).await {
        Ok(response) => response.into_inner(),
        Err(status) => {
            let _ = failures.send(call_outcome(&netdata_engine_link::CallError::from(status)));
            return;
        }
    };

    match stream.message().await {
        Ok(Some(message)) => {
            first.fetch_add(1, Ordering::SeqCst);
            // Not asking for the next message keeps this one charged.
            let _held = (message, stream);
            std::future::pending::<()>().await;
        }
        Ok(None) => {
            let _ = failures.send("ended");
        }
        Err(status) => {
            let _ = failures.send(call_outcome(&netdata_engine_link::CallError::from(status)));
        }
    }
}

// --------------------------------------------------------------------------------------------------------------------
// the client side

/// How long the client waits for the answer to `request`: the time the
/// request names plus a margin, else a fixed time.
fn reply_timeout(request: &str) -> Duration {
    let words: Vec<&str> = request.split_whitespace().collect();
    let seconds = match words.as_slice() {
        ["stall", ..] | ["oversized", ..] | ["take", ..] => return STALL_REPLY_TIMEOUT,
        ["census", seconds]
        | ["call", _, seconds]
        | ["each", seconds]
        | ["wait", _, seconds]
        | ["echo-all", seconds, ..] => seconds.parse::<u64>().ok(),
        _ => None,
    };

    match seconds {
        Some(seconds) => Duration::from_secs(seconds) + REPLY_MARGIN,
        None => REPLY_TIMEOUT,
    }
}

/// Sends one request to the engine whose control socket is under `dir`.
pub(crate) fn request(dir: &Path, request: &str) -> Result<String, String> {
    let path = socket_path(dir);
    let mut stream = std::os::unix::net::UnixStream::connect(&path)
        .map_err(|e| format!("cannot connect to {}: {e}", path.display()))?;
    stream
        .set_read_timeout(Some(reply_timeout(request)))
        .map_err(|e| e.to_string())?;

    stream
        .write_all(format!("{request}\n").as_bytes())
        .map_err(|e| format!("sending to {}: {e}", path.display()))?;
    let mut reply = String::new();
    stream
        .read_to_string(&mut reply)
        .map_err(|e| format!("reading from {}: {e}", path.display()))?;
    Ok(reply)
}

/// The `control` command.
pub(crate) fn control(args: &ControlArgs) -> std::process::ExitCode {
    match request(&args.control, &args.request.join(" ")) {
        Ok(reply) => {
            print!("{reply}");
            std::process::ExitCode::SUCCESS
        }
        Err(e) => {
            eprintln!("{e}");
            std::process::ExitCode::FAILURE
        }
    }
}

/// An engine's node.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Identity {
    pub(crate) machine_guid: String,
    pub(crate) hostname: String,
}

pub(crate) fn identity(dir: &Path) -> Result<Option<Identity>, String> {
    let reply = request(dir, "identity")?;
    let line = reply.trim_end();
    if line == "none" {
        return Ok(None);
    }

    let mut words = line.splitn(3, ' ');
    match (words.next(), words.next(), words.next()) {
        (Some("node"), Some(guid), Some(hostname)) => Ok(Some(Identity {
            machine_guid: guid.to_string(),
            hostname: hostname.to_string(),
        })),
        _ => Err(format!("unexpected identity answer: {line:?}")),
    }
}

/// One link an engine holds.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Link {
    pub(crate) machine_guid: String,
    pub(crate) direction: String,
    pub(crate) since: u128,
    pub(crate) hostname: String,
}

pub(crate) fn links(dir: &Path) -> Result<Vec<Link>, String> {
    let reply = request(dir, "links")?;
    let mut links = Vec::new();

    for line in reply.lines() {
        if line == "end" {
            return Ok(links);
        }
        let words: Vec<&str> = line.splitn(5, ' ').collect();
        let since = words.get(3).and_then(|s| s.parse::<u128>().ok());
        match (words.as_slice(), since) {
            (["link", guid, direction, _, hostname], Some(since)) => links.push(Link {
                machine_guid: guid.to_string(),
                direction: direction.to_string(),
                since,
                hostname: hostname.to_string(),
            }),
            _ => return Err(format!("unexpected links answer: {line:?}")),
        }
    }
    Err(format!("the links answer has no end: {reply:?}"))
}

/// One host of an engine's table.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Host {
    pub(crate) machine_guid: String,
    pub(crate) via: Option<String>,
    pub(crate) hops: u32,
}

pub(crate) fn hosts(dir: &Path) -> Result<Vec<Host>, String> {
    let reply = request(dir, "hosts")?;
    let mut hosts = Vec::new();

    for line in reply.lines() {
        if line == "end" {
            return Ok(hosts);
        }
        let words: Vec<&str> = line.split(' ').collect();
        let hops = words.get(3).and_then(|s| s.parse::<u32>().ok());
        match (words.as_slice(), hops) {
            (["host", guid, via, _], Some(hops)) => hosts.push(Host {
                machine_guid: guid.to_string(),
                via: match *via {
                    "-" => None,
                    via => Some(via.to_string()),
                },
                hops,
            }),
            _ => return Err(format!("unexpected hosts answer: {line:?}")),
        }
    }
    Err(format!("the hosts answer has no end: {reply:?}"))
}

/// What the far node's `Echo` handler saw.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Echoed {
    /// The neighbour the call came from.
    pub(crate) machine_guid: String,
    pub(crate) direction: String,
    pub(crate) request_id: String,
    pub(crate) origin: String,
    pub(crate) passed: bool,
    pub(crate) hostname: String,
}

/// The reply of an `echo` request: what the handler saw, or the reason the
/// call failed.
pub(crate) fn echo_reply(dir: &Path, peer: &str) -> Result<Result<Echoed, String>, String> {
    let reply = request(dir, &format!("echo {peer}"))?;
    let line = reply.trim_end();

    match line.split_once(' ') {
        Some(("ok", seen)) => match parse_echoed(seen) {
            Some(echoed) => Ok(Ok(echoed)),
            None => Err(format!("unexpected echo answer: {line:?}")),
        },
        Some(("error", reason)) => Ok(Err(reason.to_string())),
        _ => Err(format!("unexpected echo answer: {line:?}")),
    }
}

/// What `echo` and `call` print after `ok`.
fn parse_echoed(seen: &str) -> Option<Echoed> {
    let words: Vec<&str> = seen.splitn(6, ' ').collect();
    let [guid, direction, request_id, origin, passed, hostname] = words.as_slice() else {
        return None;
    };

    let passed = match *passed {
        "passed" => true,
        "direct" => false,
        _ => return None,
    };
    Some(Echoed {
        machine_guid: guid.to_string(),
        direction: direction.to_string(),
        request_id: request_id.to_string(),
        origin: origin.to_string(),
        passed,
        hostname: hostname.to_string(),
    })
}

/// The answer of a `call` request.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Called {
    /// How long the call took in the engine, all attempts.
    pub(crate) millis: u64,
    /// What the handler saw, or the reason the call failed.
    pub(crate) outcome: Result<Echoed, String>,
}

pub(crate) fn call_reply(dir: &Path, peer: &str, seconds: u64) -> Result<Called, String> {
    let reply = request(dir, &format!("call {peer} {seconds}"))?;
    let line = reply.trim_end();
    let unexpected = || format!("unexpected call answer: {line:?}");

    let words: Vec<&str> = line.splitn(3, ' ').collect();
    let [verdict, millis, rest] = words.as_slice() else {
        return Err(unexpected());
    };
    let millis = millis.parse::<u64>().map_err(|_| unexpected())?;
    let outcome = match *verdict {
        "ok" => Ok(parse_echoed(rest).ok_or_else(unexpected)?),
        "error" => Err(rest.to_string()),
        _ => return Err(unexpected()),
    };
    Ok(Called { millis, outcome })
}

/// One entry of a census.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Entry {
    pub(crate) machine_guid: String,
    /// `answered`, `unreachable`, `link-lost`, ...
    pub(crate) outcome: String,
    pub(crate) reported_by: String,
    pub(crate) version: u32,
    pub(crate) hostname: Option<String>,
}

/// The answer of a `census` request.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Census {
    pub(crate) entries: Vec<Entry>,
    /// How long the census took in the engine.
    pub(crate) millis: u64,
}

/// The engine's census of its subtree within `seconds`, or the reason the
/// engine gave for having none. The outer error is the probe's own.
pub(crate) fn census_reply(dir: &Path, seconds: u64) -> Result<Result<Census, String>, String> {
    let reply = request(dir, &format!("census {seconds}"))?;
    let mut entries = Vec::new();

    for line in reply.lines() {
        if let Some(reason) = line.strip_prefix("error ") {
            return Ok(Err(reason.to_string()));
        }
        if let Some(millis) = line.strip_prefix("end ") {
            let millis = millis
                .parse::<u64>()
                .map_err(|_| format!("unexpected census answer: {line:?}"))?;
            return Ok(Ok(Census { entries, millis }));
        }

        let words: Vec<&str> = line.splitn(6, ' ').collect();
        let version = words.get(4).and_then(|s| s.parse::<u32>().ok());
        match (words.as_slice(), version) {
            (["entry", guid, outcome, reported_by, _, hostname], Some(version)) => {
                entries.push(Entry {
                    machine_guid: guid.to_string(),
                    outcome: outcome.to_string(),
                    reported_by: reported_by.to_string(),
                    version,
                    hostname: match *hostname {
                        "-" => None,
                        hostname => Some(hostname.to_string()),
                    },
                })
            }
            _ => return Err(format!("unexpected census answer: {line:?}")),
        }
    }
    Err(format!("the census answer has no end: {reply:?}"))
}

pub(crate) fn echo_through(dir: &Path, peer: &str) -> Result<Echoed, String> {
    echo_reply(dir, peer)?.map_err(|reason| format!("echo to {peer}: error {reason}"))
}

/// What arrived of a `Count` stream.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Counted {
    pub(crate) messages: u64,
    pub(crate) bytes: u64,
    pub(crate) complete: bool,
    pub(crate) in_order: bool,
    pub(crate) millis: u64,
}

pub(crate) fn count_through(
    dir: &Path,
    peer: &str,
    count: u64,
    size: u32,
) -> Result<Counted, String> {
    let reply = request(dir, &format!("count {peer} {count} {size}"))?;
    let line = reply.trim_end();

    let words: Vec<&str> = line.split(' ').collect();
    let number = |i: usize| words.get(i).and_then(|s| s.parse::<u64>().ok());
    match (words.as_slice(), number(1), number(2), number(5)) {
        (["ok", _, _, complete, order, _], Some(messages), Some(bytes), Some(millis)) => {
            let complete = match *complete {
                "complete" => true,
                "incomplete" => false,
                _ => return Err(format!("unexpected count answer: {line:?}")),
            };
            let in_order = match *order {
                "in-order" => true,
                "out-of-order" => false,
                _ => return Err(format!("unexpected count answer: {line:?}")),
            };
            Ok(Counted {
                messages,
                bytes,
                complete,
                in_order,
                millis,
            })
        }
        _ => Err(format!("count from {peer}: {line}")),
    }
}
