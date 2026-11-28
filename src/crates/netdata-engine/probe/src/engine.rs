//! The probe as an engine: a node (`netdata-engine-rt`) serving the lab
//! service, with a control socket through which the link checks ask it for
//! its links and make it call a peer. Also the client side of that socket.
//!
//! The control protocol is one request line per connection, answered with
//! lines, then the engine closes:
//!
//! - `identity`: `node <machine guid> <hostname>`, or `none` before the
//!   first attachment;
//! - `links`: `link <machine guid> <accepted|dialled> <since> <hostname>` per
//!   link, then `end`; `since` is in microseconds from the engine's start and
//!   names a link: a new link has a new value;
//! - `echo <machine guid>`: one `Echo` call to that peer, answered with
//!   `ok <caller guid> <child|parent> <request id> <caller hostname>` as the
//!   peer's handler saw it, or `error <reason>`.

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
    /// The request: identity, links, or echo <machine guid>.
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
            netdata_engine_link::lab::LabService::new().routes(),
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
        ["echo", peer] => echo(node, peer).await,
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
            format!(
                "ok {} {direction} {} {}\n",
                caller.machine_guid, reply.request_id, caller.hostname
            )
        }
        Err(status) => format!("error {}\n", netdata_engine_link::CallError::from(status)),
    }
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

/// What the peer's `Echo` handler saw.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Echoed {
    pub(crate) machine_guid: String,
    pub(crate) direction: String,
    pub(crate) request_id: String,
    pub(crate) hostname: String,
}

pub(crate) fn echo_through(dir: &Path, peer: &str) -> Result<Echoed, String> {
    let reply = request(dir, &format!("echo {peer}"))?;
    let line = reply.trim_end();

    let words: Vec<&str> = line.splitn(5, ' ').collect();
    match words.as_slice() {
        ["ok", guid, direction, request_id, hostname] => Ok(Echoed {
            machine_guid: guid.to_string(),
            direction: direction.to_string(),
            request_id: request_id.to_string(),
            hostname: hostname.to_string(),
        }),
        _ => Err(format!("echo to {peer}: {line}")),
    }
}
