//! Development tool for the engine channel: attaches to a running agent, or
//! runs the channel's conformance checks against it. Never packaged.

use std::io::{Read, Write};
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use netdata_engine_channel::pb;
use prost::Message;

const READ_TIMEOUT: Duration = Duration::from_secs(2);
const RETRY_FOR: Duration = Duration::from_secs(2);
const MAX_FRAME: usize = 1024 * 1024;
const MAX_ENGINES: usize = 8;

type Check<'a> = (&'static str, Box<dyn Fn() -> Result<(), String> + 'a>);

#[derive(clap::Parser)]
#[command(about = "Exercise the engine channel of a running Netdata Agent")]
struct Cli {
    #[command(subcommand)]
    command: Command,
}

#[derive(clap::Args)]
#[group(required = true, multiple = false)]
struct Target {
    /// The agent's channel socket.
    #[arg(long)]
    socket: Option<PathBuf>,
    /// The agent's run directory; the socket is <dir>/engine/channel.sock.
    #[arg(long)]
    run_dir: Option<PathBuf>,
}

impl Target {
    fn socket(&self) -> PathBuf {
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
    },
}

fn main() -> std::process::ExitCode {
    let cli = <Cli as clap::Parser>::parse();

    match cli.command {
        Command::Attach { target } => attach(target.socket()),
        Command::Check {
            target,
            expect_guid,
        } => check(&target.socket(), expect_guid.as_deref()),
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
                        "attached: machine_guid={} hostname={} agent_version={}",
                        id.machine_guid, id.hostname, id.agent_version
                    ),
                    Some(netdata_engine_channel::Event::Detached(reason)) => println!("detached: {reason}"),
                    None => break,
                },
            }
        }
    });

    std::process::ExitCode::SUCCESS
}

// --------------------------------------------------------------------------------------------------------------------
// raw frames, for the checks that need a misbehaving engine

struct Raw {
    stream: std::os::unix::net::UnixStream,
}

/// What a read from the agent gave.
enum Answer {
    Frame(pb::Frame),
    Closed,
}

impl Raw {
    fn connect(socket: &Path) -> Result<Raw, String> {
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

    /// The next frame, or `Closed` when the agent ended the connection.
    fn read(&mut self) -> Result<Answer, String> {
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
            Answer::Frame(frame) => Err(format!("the connection stayed open and sent {frame:?}")),
        }
    }

    fn expect_body(&mut self) -> Result<(u64, pb::frame::Body), String> {
        match self.read()? {
            Answer::Closed => Err("the agent closed the connection".to_string()),
            Answer::Frame(pb::Frame {
                id,
                body: Some(body),
            }) => Ok((id, body)),
            Answer::Frame(frame) => Err(format!("a frame with no body: {frame:?}")),
        }
    }

    /// Sends a hello and returns the agent's answer, checking that it repeats the id.
    fn hello(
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

fn expect_welcome(body: pb::frame::Body) -> Result<pb::Welcome, String> {
    match body {
        pb::frame::Body::Welcome(welcome) => Ok(welcome),
        other => Err(format!("expected welcome, got {other:?}")),
    }
}

fn expect_refused(
    body: pb::frame::Body,
    reason: pb::refused::Reason,
) -> Result<pb::Refused, String> {
    match body {
        pb::frame::Body::Refused(refused) if refused.reason == reason as i32 => Ok(refused),
        other => Err(format!("expected refused with {reason:?}, got {other:?}")),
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
            (got, body) => return Err(format!("request {id} got id {got} with {body:?}")),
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

fn check(socket: &Path, expect_guid: Option<&str>) -> std::process::ExitCode {
    let checks: Vec<Check> = vec![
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

    if failed == 0 {
        std::process::ExitCode::SUCCESS
    } else {
        std::process::ExitCode::FAILURE
    }
}
