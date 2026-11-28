//! The probe as an engine: a node (`netdata-engine-rt`) serving the lab
//! service, with a control socket through which the checks ask it for its
//! links and its table of hosts, and make it call a node. Also the client
//! side of that socket.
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
//!   `error <messages> <bytes> <reason>` with what had arrived.
//!
//! A reason is the text of `netdata_engine_link::CallError`.

use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt};

use netdata_engine_link::lab::pb as lab;

const CONTROL_SOCKET: &str = "control.sock";
/// A UNIX socket path longer than this is cut silently by some systems.
const MAX_SOCKET_PATH: usize = 100;
const REQUEST_TIMEOUT: Duration = Duration::from_secs(2);
const CHANNEL_WAIT: Duration = Duration::from_secs(2);
const ECHO_DEADLINE: Duration = Duration::from_secs(5);
const COUNT_DEADLINE: Duration = Duration::from_secs(60);
const REPLY_TIMEOUT: Duration = Duration::from_secs(10);
const STOP_WAIT: Duration = Duration::from_secs(5);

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
}

#[derive(clap::Args)]
pub(crate) struct ControlArgs {
    /// The directory of the engine's control socket.
    #[arg(long)]
    control: PathBuf,
    /// The request: identity, links, hosts, echo <machine guid>, or count <machine guid> <count> <size>.
    #[arg(required = true, num_args = 1..)]
    request: Vec<String>,
}

fn socket_path(dir: &Path) -> PathBuf {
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
            manager: netdata_engine_link::ManagerConfig::default(),
        };
        let node = netdata_engine_rt::Node::spawn(
            config,
            netdata_engine_link::lab::LabService::new().services(),
        );

        let mut terminate =
            tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate())
                .expect("install the SIGTERM handler");

        let code = loop {
            tokio::select! {
                _ = terminate.recv() => break 0,
                _ = tokio::signal::ctrl_c() => break 0,
                reason = node.stopped() => {
                    eprintln!("the node stopped: {reason}");
                    break 1;
                }
                accepted = listener.accept() => match accepted {
                    Ok((stream, _)) => {
                        tokio::spawn(serve(stream, node.clone(), start));
                    }
                    Err(e) => eprintln!("control socket: {e}"),
                },
            }
        };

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

async fn serve(stream: tokio::net::UnixStream, node: netdata_engine_rt::Node, start: Instant) {
    let (reader, mut writer) = stream.into_split();
    let mut reader = tokio::io::BufReader::new(reader.take(1024));
    let mut line = String::new();

    match tokio::time::timeout(REQUEST_TIMEOUT, reader.read_line(&mut line)).await {
        Ok(Ok(_)) => {}
        Ok(Err(_)) | Err(_) => return,
    }

    let reply = answer(line.trim(), &node, start).await;
    let _ = writer.write_all(reply.as_bytes()).await;
}

async fn answer(request: &str, node: &netdata_engine_rt::Node, start: Instant) -> String {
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
        _ => "error unknown request\n".to_string(),
    }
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
        Ok(reply) => {
            let reply = reply.into_inner();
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
                "ok {} {direction} {} {} {passed} {}\n",
                caller.machine_guid, reply.request_id, caller.origin, caller.hostname
            )
        }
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

// --------------------------------------------------------------------------------------------------------------------
// the client side

/// Sends one request to the engine whose control socket is under `dir`.
pub(crate) fn request(dir: &Path, request: &str) -> Result<String, String> {
    let path = socket_path(dir);
    let mut stream = std::os::unix::net::UnixStream::connect(&path)
        .map_err(|e| format!("cannot connect to {}: {e}", path.display()))?;
    stream
        .set_read_timeout(Some(REPLY_TIMEOUT))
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

    let words: Vec<&str> = line.splitn(7, ' ').collect();
    match words.as_slice() {
        ["ok", guid, direction, request_id, origin, passed, hostname] => {
            let passed = match *passed {
                "passed" => true,
                "direct" => false,
                _ => return Err(format!("unexpected echo answer: {line:?}")),
            };
            Ok(Ok(Echoed {
                machine_guid: guid.to_string(),
                direction: direction.to_string(),
                request_id: request_id.to_string(),
                origin: origin.to_string(),
                passed,
                hostname: hostname.to_string(),
            }))
        }
        ["error", ..] => Ok(Err(line.trim_start_matches("error ").to_string())),
        _ => Err(format!("unexpected echo answer: {line:?}")),
    }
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
