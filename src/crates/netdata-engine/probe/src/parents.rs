//! Checks 17 to 22: the parents an agent reports, stream key verdicts and the
//! link certificate. They run against a parent (the target of `check`) and a
//! child agent that streams to it.

use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use netdata_engine_channel::{ApiKey, Event, KeyVerdict, Links, Parents};

use crate::{Answer, Check, Raw, describe_body, expect_welcome, pb};

const ATTACH_WAIT: Duration = Duration::from_secs(3);
const CONNECTED_WAIT: Duration = Duration::from_secs(15);
const FOLLOW_DISCONNECT_WITHIN: Duration = Duration::from_secs(5);

/// Checks 17, 18, 20, 21 and 22; they run only when `--child-run-dir` is given,
/// and the target of `check` is then the child's parent.
#[derive(clap::Args)]
pub(crate) struct ParentArgs {
    /// The run directory of a child agent that streams to the target.
    #[arg(long)]
    pub(crate) child_run_dir: Option<PathBuf>,
    /// The child's process id, to find its stream connection for stream-unchanged.
    #[arg(long)]
    child_pid: Option<u32>,
    /// The destination the child streams to, as configured without ":SSL".
    #[arg(long)]
    expect_destination: Option<String>,
    /// The child streams to it with TLS.
    #[arg(long)]
    expect_parent_tls: bool,
    /// The numeric address and port of the child's stream connection, for example 127.0.0.1:19999.
    #[arg(long)]
    expect_parent_address: Option<String>,
    /// The CAfile the child's streaming uses.
    #[arg(long)]
    expect_ca_file: Option<PathBuf>,
    /// An enabled stream API key of the target.
    #[arg(long)]
    pub(crate) key_valid: Option<String>,
    /// A disabled stream API key of the target.
    #[arg(long)]
    key_disabled: Option<String>,
    /// An enabled key of the target that does not allow --client-ip.
    #[arg(long)]
    key_ip_not_allowed: Option<String>,
    /// The client address sent with ValidateStreamKey, as the agent formats it.
    #[arg(long, default_value = "localhost")]
    client_ip: String,
    /// The certificate file the target must name in its Welcome, as configured.
    #[arg(long)]
    expect_certificate: Option<PathBuf>,
    /// The key file the target must name in its Welcome.
    #[arg(long)]
    expect_key: Option<PathBuf>,
}

/// Check 19.
#[derive(clap::Args)]
pub(crate) struct FollowArgs {
    /// The run directory of the child agent.
    #[arg(long)]
    child_run_dir: PathBuf,
    /// The parent's web port as host:port; the check notes when it refuses connections.
    #[arg(long)]
    parent_agent: String,
    /// The destination the child streams to, as configured without ":SSL".
    #[arg(long)]
    expect_destination: String,
    /// The overall limit, in seconds.
    #[arg(long, default_value_t = 180)]
    timeout: u64,
}

fn child_socket(run_dir: &Path) -> PathBuf {
    run_dir.join("engine").join("channel.sock")
}

/// A random version 4 UUID, as text.
pub(crate) fn random_uuid() -> Result<String, String> {
    let mut b = crate::nonce()?;
    b[6] = (b[6] & 0x0f) | 0x40;
    b[8] = (b[8] & 0x3f) | 0x80;

    let mut s = String::with_capacity(36);
    for (i, byte) in b.iter().enumerate() {
        if matches!(i, 4 | 6 | 8 | 10) {
            s.push('-');
        }
        s.push_str(&format!("{byte:02x}"));
    }
    Ok(s)
}

/// The agent's Welcome, through a raw engine.
fn welcome_of(socket: &Path) -> Result<pb::Welcome, String> {
    let mut raw = Raw::connect(socket)?;
    expect_welcome(raw.hello(1, 1, false)?)
}

/// An engine attached through the library, without links.
struct Engine {
    channel: netdata_engine_channel::Channel,
    events: tokio::sync::mpsc::Receiver<Event>,
}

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
            Ok(Some(Event::Attached(_))) => return Ok(Engine { channel, events }),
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

/// The first `Parents` until `deadline` for which `accept` gives `Ok`; otherwise
/// the last reason it gave.
async fn wait_parents<T>(
    engine: &mut Engine,
    deadline: tokio::time::Instant,
    mut accept: impl FnMut(&Parents) -> Result<T, String>,
) -> Result<T, String> {
    let mut last = "no parents event".to_string();

    loop {
        match tokio::time::timeout_at(deadline, engine.events.recv()).await {
            Ok(Some(Event::Parents(parents))) => match accept(&parents) {
                Ok(value) => return Ok(value),
                Err(why) => last = why,
            },
            Ok(Some(Event::Detached(reason))) => last = format!("detached: {reason}"),
            Ok(Some(_)) => continue,
            Ok(None) => return Err("the channel task ended".to_string()),
            Err(_) => return Err(format!("in time: {last}")),
        }
    }
}

/// Whether the parent named `destination` is connected, or why it cannot say.
fn connected_to(parents: &Parents, destination: &str) -> Result<bool, String> {
    match parents
        .parents
        .iter()
        .find(|p| p.destination == destination)
    {
        Some(parent) => Ok(parent.connected),
        None => Err(format!("no parent '{destination}' in {parents:?}")),
    }
}

/// The child's TCP connections to the parent's port, (socket inode, local port)
/// sorted: one for its own host, and one for each host it forwards.
type StreamConnection = Result<Vec<(u64, u16)>, String>;

pub(crate) struct Checks<'a> {
    runtime: &'a tokio::runtime::Runtime,
    socket: &'a Path,
    child_socket: PathBuf,
    args: &'a ParentArgs,
}

impl<'a> Checks<'a> {
    pub(crate) fn new(
        runtime: &'a tokio::runtime::Runtime,
        socket: &'a Path,
        args: &'a ParentArgs,
    ) -> Option<Checks<'a>> {
        let child_run_dir = args.child_run_dir.as_deref()?;

        Some(Checks {
            runtime,
            socket,
            child_socket: child_socket(child_run_dir),
            args,
        })
    }

    pub(crate) fn add(&'a self, checks: &mut Vec<Check<'a>>) {
        checks.push(("parents-none", Box::new(move || self.parents_none())));
        checks.push((
            "parents-connected",
            Box::new(move || self.parents_connected()),
        ));

        if self.args.key_valid.is_some() {
            checks.push(("key-valid", Box::new(move || self.key_valid())));
            checks.push(("key-unknown", Box::new(move || self.key_unknown())));
        }
        if self.args.key_disabled.is_some() {
            checks.push(("key-disabled", Box::new(move || self.key_disabled())));
        }
        if self.args.key_ip_not_allowed.is_some() {
            checks.push((
                "key-ip-not-allowed",
                Box::new(move || self.key_ip_not_allowed()),
            ));
        }
        if self.args.key_valid.is_some() {
            checks.push(("guid-is-self", Box::new(move || self.guid_is_self())));
        }

        checks.push(("certificate", Box::new(move || self.certificate())));
    }

    /// 17: the target has no destination; its first frame after Welcome is an empty Parents.
    fn parents_none(&self) -> Result<(), String> {
        let mut raw = Raw::connect(self.socket)?;
        expect_welcome(raw.hello(1, 1, false)?)?;

        let parents = match raw.read_raw()? {
            Answer::Frame(pb::Frame {
                id,
                body: Some(pb::frame::Body::Parents(parents)),
            }) => {
                if id != 0 {
                    return Err(format!("the parents frame has id {id}"));
                }
                Parents::from(parents)
            }
            Answer::Frame(pb::Frame {
                body: Some(body), ..
            }) => {
                return Err(format!(
                    "the frame after welcome is {}",
                    describe_body(&body)
                ));
            }
            Answer::Frame(_) => return Err("the frame after welcome has no body".to_string()),
            Answer::Closed => return Err("the agent closed after welcome".to_string()),
        };

        if !parents.parents.is_empty() || parents.api_key.is_some() {
            return Err(format!("expected empty parents, got {parents:?}"));
        }

        Ok(())
    }

    /// 18: the child names its destination, connected, with the parent's address,
    /// TLS as configured, links yes and the parent's machine GUID.
    fn parents_connected(&self) -> Result<(), String> {
        let Some(destination) = self.args.expect_destination.as_deref() else {
            return Err("--expect-destination is required".to_string());
        };

        let parent_guid = welcome_of(self.socket)?
            .identity
            .map(|id| id.machine_guid)
            .unwrap_or_default();

        self.runtime.block_on(async {
            let mut child = attach(&self.child_socket).await?;
            let deadline = tokio::time::Instant::now() + CONNECTED_WAIT;

            wait_parents(&mut child, deadline, |parents| {
                let Some(parent) = parents
                    .parents
                    .iter()
                    .find(|p| p.destination == destination)
                else {
                    return Err(format!("no parent '{destination}' in {parents:?}"));
                };

                let mut wrong = Vec::new();
                if !parent.connected {
                    wrong.push("not connected".to_string());
                }
                if let Some(address) = self.args.expect_parent_address.as_deref() {
                    if parent.address.as_deref() != Some(address) {
                        wrong.push(format!("address {:?}, expected {address}", parent.address));
                    }
                }
                if parent.tls != self.args.expect_parent_tls {
                    wrong.push(format!("tls {}", parent.tls));
                }
                if parent.links != Links::Yes {
                    wrong.push(format!("links {:?}", parent.links));
                }
                if parent.machine_guid.as_deref() != Some(parent_guid.as_str()) {
                    wrong.push(format!(
                        "machine GUID {:?}, the parent's is {parent_guid}",
                        parent.machine_guid
                    ));
                }
                if parents.api_key.is_none() {
                    wrong.push("no API key".to_string());
                }
                if !parents.verify_certificate || parents.verify_server_name {
                    wrong.push(format!(
                        "verify_certificate {} verify_server_name {}",
                        parents.verify_certificate, parents.verify_server_name
                    ));
                }
                if parents.ca_file != self.args.expect_ca_file {
                    wrong.push(format!(
                        "ca_file {:?}, expected {:?}",
                        parents.ca_file, self.args.expect_ca_file
                    ));
                }

                if wrong.is_empty() {
                    Ok(())
                } else {
                    Err(format!("{destination}: {}", wrong.join(", ")))
                }
            })
            .await
        })
    }

    fn verdict(&self, key: &str, guid: &str) -> Result<KeyVerdict, String> {
        self.runtime.block_on(async {
            let engine = attach(self.socket).await?;
            engine
                .channel
                .validate_stream_key(&ApiKey::new(key), guid, &self.args.client_ip)
                .await
                .map_err(|e| e.to_string())
        })
    }

    /// A machine GUID the target accepts: the child's, which streams to it.
    fn child_guid(&self) -> Result<String, String> {
        welcome_of(&self.child_socket)?
            .identity
            .map(|id| id.machine_guid)
            .ok_or_else(|| "the child's welcome has no identity".to_string())
    }

    fn expect_refused(&self, key: &str, guid: &str, reason: &str) -> Result<(), String> {
        match self.verdict(key, guid)? {
            KeyVerdict::Refused { reason: got } if got.contains(reason) => Ok(()),
            other => Err(format!("expected a refusal with '{reason}', got {other:?}")),
        }
    }

    fn key_valid(&self) -> Result<(), String> {
        let key = self.args.key_valid.as_deref().unwrap_or_default();
        match self.verdict(key, &self.child_guid()?)? {
            KeyVerdict::Accepted => Ok(()),
            other => Err(format!("expected accepted, got {other:?}")),
        }
    }

    fn key_unknown(&self) -> Result<(), String> {
        self.expect_refused(
            &random_uuid()?,
            &self.child_guid()?,
            "API key is not enabled in stream.conf (DENIED)",
        )
    }

    fn key_disabled(&self) -> Result<(), String> {
        let key = self.args.key_disabled.as_deref().unwrap_or_default();
        self.expect_refused(
            key,
            &self.child_guid()?,
            "API key is not enabled in stream.conf (DENIED)",
        )
    }

    fn key_ip_not_allowed(&self) -> Result<(), String> {
        let key = self.args.key_ip_not_allowed.as_deref().unwrap_or_default();
        self.expect_refused(
            key,
            &self.child_guid()?,
            "API key is not allowed from this IP (DENIED)",
        )
    }

    fn guid_is_self(&self) -> Result<(), String> {
        let key = self.args.key_valid.as_deref().unwrap_or_default();
        let own = welcome_of(self.socket)?
            .identity
            .map(|id| id.machine_guid)
            .unwrap_or_default();
        self.expect_refused(key, &own, "machine UUID is my own (LOCALHOST)")
    }

    /// 21: the target names the files configured as its certificate and key,
    /// whether or not they exist.
    fn certificate(&self) -> Result<(), String> {
        let welcome = welcome_of(self.socket)?;
        let got = welcome
            .link_certificate
            .map(|c| (c.certificate_path, c.key_path))
            .unwrap_or_default();

        let expected = match (&self.args.expect_certificate, &self.args.expect_key) {
            (Some(cert), Some(key)) => (cert.display().to_string(), key.display().to_string()),
            (None, None) => (String::new(), String::new()),
            _ => {
                return Err(
                    "give both --expect-certificate and --expect-key, or neither".to_string(),
                );
            }
        };

        if got != expected {
            return Err(format!(
                "link_certificate is {got:?}, expected {expected:?}"
            ));
        }
        Ok(())
    }

    /// 22, first half: the child's stream connections before the other checks.
    pub(crate) fn stream_connection(&self) -> StreamConnection {
        let Some(pid) = self.args.child_pid else {
            return Err("--child-pid is required".to_string());
        };
        let Some(port) = self
            .args
            .expect_parent_address
            .as_deref()
            .and_then(|a| a.rsplit(':').next())
            .and_then(|p| p.parse::<u16>().ok())
        else {
            return Err("--expect-parent-address with a port is required".to_string());
        };

        stream_connection(pid, port)
    }

    /// 22, second half: the same connections after them, and still connected.
    pub(crate) fn stream_unchanged(&self, before: StreamConnection) -> Result<(), String> {
        let before = before.map_err(|e| format!("before the checks: {e}"))?;
        let after = self
            .stream_connection()
            .map_err(|e| format!("after the checks: {e}"))?;

        if before != after {
            return Err(format!(
                "the stream connections (inode, local port) were {before:?}, now {after:?}"
            ));
        }

        let Some(destination) = self.args.expect_destination.as_deref() else {
            return Err("--expect-destination is required".to_string());
        };
        self.runtime.block_on(async {
            let mut child = attach(&self.child_socket).await?;
            let deadline = tokio::time::Instant::now() + ATTACH_WAIT;
            wait_parents(&mut child, deadline, |parents| {
                match connected_to(parents, destination)? {
                    true => Ok(()),
                    false => Err(format!("'{destination}' is not connected")),
                }
            })
            .await
        })
    }
}

/// The established TCP connections of `pid` to remote port `port`.
pub(crate) fn stream_connection(pid: u32, port: u16) -> StreamConnection {
    let mut inodes = Vec::new();
    for table in ["tcp", "tcp6"] {
        let path = format!("/proc/{pid}/net/{table}");
        let text = std::fs::read_to_string(&path).map_err(|e| format!("{path}: {e}"))?;

        for line in text.lines().skip(1) {
            let fields: Vec<&str> = line.split_whitespace().collect();
            if fields.len() < 10 || fields[3] != "01" {
                continue;
            }

            let remote_port = fields[2]
                .rsplit(':')
                .next()
                .and_then(|p| u16::from_str_radix(p, 16).ok());
            let local_port = fields[1]
                .rsplit(':')
                .next()
                .and_then(|p| u16::from_str_radix(p, 16).ok());
            let inode = fields[9].parse::<u64>().ok();

            if let (Some(remote), Some(local), Some(inode)) = (remote_port, local_port, inode) {
                if remote == port {
                    inodes.push((inode, local));
                }
            }
        }
    }

    // the table is the whole network namespace; keep the sockets the process owns
    let dir = format!("/proc/{pid}/fd");
    let mut owned = Vec::new();
    for entry in std::fs::read_dir(&dir).map_err(|e| format!("{dir}: {e}"))? {
        let Ok(entry) = entry else { continue };
        let Ok(target) = std::fs::read_link(entry.path()) else {
            continue;
        };
        let target = target.to_string_lossy().to_string();

        for (inode, local) in &inodes {
            if target == format!("socket:[{inode}]") {
                owned.push((*inode, *local));
            }
        }
    }

    if owned.is_empty() {
        return Err(format!(
            "process {pid} has no established connection to port {port}"
        ));
    }

    owned.sort_unstable();
    Ok(owned)
}

/// Check 19.
pub(crate) fn follow(args: &FollowArgs) -> std::process::ExitCode {
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .enable_all()
        .build()
        .expect("build the tokio runtime");

    match runtime.block_on(follow_check(args)) {
        Ok(()) => {
            println!("PASS parents-follow");
            std::process::ExitCode::SUCCESS
        }
        Err(e) => {
            println!("FAIL parents-follow: {e}");
            std::process::ExitCode::FAILURE
        }
    }
}

/// Notes the first moment `agent` refuses a TCP connection.
fn watch_refusal(agent: String, refused: Arc<Mutex<Option<Instant>>>, until: Instant) {
    std::thread::spawn(move || {
        while Instant::now() < until {
            if let Err(e) = std::net::TcpStream::connect(&agent) {
                if e.kind() == std::io::ErrorKind::ConnectionRefused {
                    *refused.lock().unwrap() = Some(Instant::now());
                    return;
                }
            }
            std::thread::sleep(Duration::from_millis(50));
        }
    });
}

async fn follow_check(args: &FollowArgs) -> Result<(), String> {
    let destination = args.expect_destination.as_str();
    let started = Instant::now();
    let until = started + Duration::from_secs(args.timeout);
    let deadline = tokio::time::Instant::now() + Duration::from_secs(args.timeout);

    let mut child = attach(&child_socket(&args.child_run_dir)).await?;

    wait_parents(&mut child, deadline, |p| {
        match connected_to(p, destination)? {
            true => Ok(()),
            false => Err(format!("'{destination}' is not connected")),
        }
    })
    .await
    .map_err(|e| format!("waiting for connected: {e}"))?;
    eprintln!("parents-follow: connected; restart the parent now");

    let refused = Arc::new(Mutex::new(None));
    watch_refusal(args.parent_agent.clone(), refused.clone(), until);

    // a Parents saying not connected, no later than 5 s after the port refuses
    let disconnected_at = loop {
        let refused_at = *refused.lock().unwrap();
        let limit = match refused_at {
            Some(at) => tokio::time::Instant::from_std(at + FOLLOW_DISCONNECT_WITHIN),
            None => deadline,
        };

        // poll the refusal watcher at least every 100 ms
        let wait = (tokio::time::Instant::now() + Duration::from_millis(100)).min(limit);
        match tokio::time::timeout_at(wait, child.events.recv()).await {
            Ok(Some(Event::Parents(p))) => {
                if !connected_to(&p, destination)? {
                    break Instant::now();
                }
            }
            Ok(Some(_)) => {}
            Ok(None) => return Err("the channel task ended".to_string()),
            Err(_) if tokio::time::Instant::now() >= limit => {
                return Err(match refused_at {
                    Some(_) => format!(
                        "no parents with '{destination}' not connected within \
                         {FOLLOW_DISCONNECT_WITHIN:?} of the parent's port refusing"
                    ),
                    None => "the parent's port never refused a connection".to_string(),
                });
            }
            Err(_) => {}
        }
    };

    // the port must have refused, even if the stream noticed first
    loop {
        if let Some(at) = *refused.lock().unwrap() {
            if disconnected_at > at + FOLLOW_DISCONNECT_WITHIN {
                return Err(
                    "not connected arrived later than 5 s after the port refused".to_string(),
                );
            }
            break;
        }
        if Instant::now() >= until {
            return Err("the parent's port never refused a connection".to_string());
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    eprintln!(
        "parents-follow: not connected after {:?}",
        disconnected_at.duration_since(started)
    );

    wait_parents(&mut child, deadline, |p| {
        match connected_to(p, destination)? {
            true => Ok(()),
            false => Err(format!("'{destination}' is not connected")),
        }
    })
    .await
    .map_err(|e| format!("waiting to be connected again: {e}"))?;
    eprintln!(
        "parents-follow: connected again after {:?}",
        started.elapsed()
    );

    Ok(())
}
