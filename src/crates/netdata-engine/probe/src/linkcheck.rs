//! Checks 30 to 37: two engines (the `engine` command) on a parent agent and
//! on a child that streams to it, linked; and a link dialled by hand, for the
//! refusals. The engines are started and stopped by the caller; the checks
//! reach them through their control sockets and read their logs.

use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use crate::engine::{self, Identity};

const IDENTITY_WAIT: Duration = Duration::from_secs(10);
const LINK_UP_WAIT: Duration = Duration::from_secs(20);
const LOG_WAIT: Duration = Duration::from_secs(3);
const POLL: Duration = Duration::from_millis(50);
const CONNECT_TIMEOUT: Duration = Duration::from_secs(5);

/// What the channel crate logs at every attachment.
const ATTACHED_LINE: &str = "engine channel attached";
/// What the node logs when a dial target is sent to the manager.
const TARGET_LINE: &str = "link target changed";
/// What the node logs when it builds its serving TLS configuration.
const SERVING_TLS_LINE: &str = "link serving TLS configuration loaded";
/// The node's log line for a connection whose TLS handshake failed: the
/// acceptor never read a hello.
const HANDSHAKE_FAILED_LINE: &str = "link connection not accepted: TLS handshake failed";
const TLS_REQUIRED_LINE: &str =
    "link connection not accepted: the port requires TLS but the dialler sent plaintext";

/// The TLS of a link dialled by hand.
#[derive(clap::Args, Clone)]
pub(crate) struct TlsArgs {
    /// Speak TLS after the opening.
    #[arg(long)]
    tls: bool,
    /// Trusted certificates beside the system store.
    #[arg(long)]
    ca_file: Option<PathBuf>,
    /// Accept any certificate.
    #[arg(long)]
    no_verify: bool,
}

impl TlsArgs {
    /// No TLS after the opening.
    pub(crate) fn plaintext() -> TlsArgs {
        TlsArgs {
            tls: false,
            ca_file: None,
            no_verify: false,
        }
    }
}

#[derive(clap::Args)]
pub(crate) struct DialArgs {
    /// The agent's web port as host:port.
    #[arg(long)]
    agent: String,
    /// The machine GUID the hello names; a random one when not given.
    #[arg(long)]
    machine_guid: Option<String>,
    /// The host name the hello names.
    #[arg(long, default_value = "probe-by-hand")]
    hostname: String,
    /// The stream API key the hello carries.
    #[arg(long)]
    key: String,
    #[command(flatten)]
    tls: TlsArgs,
}

/// The two engines of a pair.
#[derive(clap::Args)]
pub(crate) struct PairArgs {
    /// The control directory of the parent agent's engine.
    #[arg(long)]
    parent_control: PathBuf,
    /// The control directory of the child agent's engine.
    #[arg(long)]
    child_control: PathBuf,
    /// The parent agent's port that the child streams to, host:port; dials by hand go there too.
    #[arg(long)]
    agent: String,
    /// The log of the parent's engine.
    #[arg(long)]
    parent_log: PathBuf,
    /// The log of the child's engine.
    #[arg(long)]
    child_log: PathBuf,
    /// How dials by hand speak to the port; --tls also means the engines' link must be encrypted.
    #[command(flatten)]
    tls: TlsArgs,
}

#[derive(clap::Args)]
pub(crate) struct LinkCheckArgs {
    #[command(flatten)]
    pair: PairArgs,
    /// An enabled stream API key of the parent.
    #[arg(long)]
    key_valid: String,
    /// A disabled stream API key of the parent.
    #[arg(long)]
    key_disabled: String,
    /// An enabled key of the parent that does not allow the probe's address.
    #[arg(long)]
    key_ip_not_allowed: String,
    /// A certificate the parent does not present, trusted by the dial of wrong-trust.
    #[arg(long)]
    other_ca_file: Option<PathBuf>,
    /// The port forces TLS: also run tls-forced.
    #[arg(long)]
    tls_required: bool,
    /// The child agent's process id, for stream-unchanged.
    #[arg(long)]
    child_pid: u32,
}

#[derive(clap::Args)]
pub(crate) struct RelinkArgs {
    #[command(flatten)]
    pair: PairArgs,
    /// The name of the check to print: link-up, engine-restart or agent-restart.
    #[arg(long)]
    name: String,
    /// The child engine's link to the parent before (its `since`); the link must be a new one.
    #[arg(long)]
    new_link_after: Option<u128>,
    /// When the parent's engine was stopped, in nanoseconds since the epoch.
    #[arg(long)]
    stopped_at_ns: Option<u128>,
    /// Prompt for a restart of the parent agent and wait until its engine attached again.
    #[arg(long)]
    agent_restart: bool,
    /// An enabled stream API key of the parent, for the dial by hand after an agent restart.
    #[arg(long)]
    key_valid: Option<String>,
    /// The limit, in seconds.
    #[arg(long, default_value_t = 20)]
    within: u64,
}

// --------------------------------------------------------------------------------------------------------------------
// a link dialled by hand

/// What a dial by hand ended with.
#[derive(Debug)]
pub(crate) enum Dialled {
    Admitted(netdata_engine_link::PeerNode),
    NotAdmitted,
    Busy,
    /// The TLS handshake failed; the dialler writes its hello only after it.
    TlsHandshake(String),
    /// The far side closed the connection before its answer.
    Closed,
    Other(String),
}

impl std::fmt::Display for Dialled {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Dialled::Admitted(peer) => {
                write!(f, "admitted by {} ({})", peer.machine_guid, peer.hostname)
            }
            Dialled::NotAdmitted => f.write_str("not admitted"),
            Dialled::Busy => f.write_str("refused as busy"),
            Dialled::TlsHandshake(e) => write!(f, "TLS handshake failed: {e}"),
            Dialled::Closed => f.write_str("closed by the far side before its answer"),
            Dialled::Other(e) => f.write_str(e),
        }
    }
}

/// The host of `host:port`, for the TLS server name.
fn host_of(agent: &str) -> &str {
    match agent.rsplit_once(':') {
        Some((host, _)) => host.trim_start_matches('[').trim_end_matches(']'),
        None => agent,
    }
}

fn port_of(agent: &str) -> Result<u16, String> {
    agent
        .rsplit_once(':')
        .and_then(|(_, port)| port.parse().ok())
        .ok_or_else(|| format!("no port in {agent}"))
}

/// Dials one link and closes it at once when it is admitted.
pub(crate) async fn dial_by_hand(
    agent: &str,
    machine_guid: &str,
    hostname: &str,
    key: &str,
    tls: &TlsArgs,
) -> Dialled {
    match open_link(agent, machine_guid, hostname, key, tls).await {
        Ok(link) => {
            let peer = link.peer().clone();
            link.close();
            Dialled::Admitted(peer)
        }
        Err(dialled) => dialled,
    }
}

/// Dials one link and keeps it; what the dial ended with when it was not
/// admitted. The link serves the lab service.
pub(crate) async fn open_link(
    agent: &str,
    machine_guid: &str,
    hostname: &str,
    key: &str,
    tls: &TlsArgs,
) -> Result<netdata_engine_link::Link, Dialled> {
    let dial_tls = match tls.tls {
        false => netdata_engine_link::DialTls::Off,
        true => {
            let policy = netdata_engine_link::TrustPolicy {
                verify_certificate: !tls.no_verify,
                verify_server_name: false,
                ca_file: tls.ca_file.clone(),
                ca_path: None,
            };
            let config = match netdata_engine_link::client_config(&policy) {
                Ok(config) => config,
                Err(e) => return Err(Dialled::Other(format!("TLS client configuration: {e}"))),
            };
            let server_name =
                match rustls::pki_types::ServerName::try_from(host_of(agent).to_string()) {
                    Ok(name) => name,
                    Err(e) => return Err(Dialled::Other(format!("server name: {e}"))),
                };
            netdata_engine_link::DialTls::On {
                config,
                server_name,
            }
        }
    };

    let connect = tokio::net::TcpStream::connect(agent);
    let tcp = match tokio::time::timeout(CONNECT_TIMEOUT, connect).await {
        Ok(Ok(tcp)) => tcp,
        Ok(Err(e)) => return Err(Dialled::Other(format!("cannot connect to {agent}: {e}"))),
        Err(_) => {
            return Err(Dialled::Other(format!(
                "no connection to {agent} within {CONNECT_TIMEOUT:?}"
            )));
        }
    };

    let local = netdata_engine_link::LocalNode {
        machine_guid: machine_guid.to_string(),
        hostname: hostname.to_string(),
    };
    let dialled = netdata_engine_link::dial(
        tcp,
        dial_tls,
        &local,
        &netdata_engine_link::ApiKey::new(key),
        netdata_engine_link::lab::LabService::new().services(),
        &netdata_engine_link::LinkConfig::default(),
    )
    .await;

    match dialled {
        Ok(link) => Ok(link),
        Err(netdata_engine_link::DialError::NotAdmitted) => Err(Dialled::NotAdmitted),
        Err(netdata_engine_link::DialError::Busy) => Err(Dialled::Busy),
        Err(netdata_engine_link::DialError::TlsHandshake(e)) => {
            Err(Dialled::TlsHandshake(e.to_string()))
        }
        Err(netdata_engine_link::DialError::Closed) => Err(Dialled::Closed),
        Err(e) => Err(Dialled::Other(e.to_string())),
    }
}

pub(crate) fn runtime() -> tokio::runtime::Runtime {
    tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .enable_all()
        .build()
        .expect("build the tokio runtime")
}

/// The `dial` command: prints one line, what the dial ended with.
pub(crate) fn dial(args: &DialArgs) -> std::process::ExitCode {
    let machine_guid = match &args.machine_guid {
        Some(guid) => guid.clone(),
        None => match crate::parents::random_uuid() {
            Ok(guid) => guid,
            Err(e) => {
                eprintln!("{e}");
                return std::process::ExitCode::FAILURE;
            }
        },
    };

    let dialled = runtime().block_on(dial_by_hand(
        &args.agent,
        &machine_guid,
        &args.hostname,
        &args.key,
        &args.tls,
    ));
    println!("{dialled}");
    std::process::ExitCode::SUCCESS
}

// --------------------------------------------------------------------------------------------------------------------
// helpers of the checks

/// Polls `what` until it gives `Ok`, or `within` passed; then its last error.
pub(crate) fn wait_until<T>(
    within: Duration,
    mut what: impl FnMut() -> Result<T, String>,
) -> Result<T, String> {
    let deadline = Instant::now() + within;
    loop {
        match what() {
            Ok(value) => return Ok(value),
            Err(e) if Instant::now() >= deadline => return Err(format!("within {within:?}: {e}")),
            Err(_) => std::thread::sleep(POLL),
        }
    }
}

fn read_log(path: &Path) -> Result<String, String> {
    std::fs::read(path)
        .map(|bytes| String::from_utf8_lossy(&bytes).into_owned())
        .map_err(|e| format!("{}: {e}", path.display()))
}

fn count_lines(path: &Path, needle: &str) -> Result<usize, String> {
    Ok(read_log(path)?
        .lines()
        .filter(|l| l.contains(needle))
        .count())
}

/// Waits until `path` has more than `before` lines with `needle`.
fn wait_for_line(path: &Path, needle: &str, before: usize, within: Duration) -> Result<(), String> {
    wait_until(within, || match count_lines(path, needle)? {
        n if n > before => Ok(()),
        _ => Err(format!("no new line '{needle}' in {}", path.display())),
    })
}

pub(crate) fn is_uuid(text: &str) -> bool {
    text.len() == 36
        && text.chars().enumerate().all(|(i, c)| match i {
            8 | 13 | 18 | 23 => c == '-',
            _ => c.is_ascii_hexdigit(),
        })
}

fn now_ns() -> u128 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0)
}

/// The two engines, once both have attached.
struct Pair<'a> {
    args: &'a PairArgs,
    parent: Identity,
    child: Identity,
}

/// The engines' link as each end holds it: (`since` on the child, `since` on the parent).
type EnginesLink = (u128, u128);

impl<'a> Pair<'a> {
    fn new(args: &'a PairArgs, within: Duration) -> Result<Pair<'a>, String> {
        let attached = |dir: &Path| {
            wait_until(within, || match engine::identity(dir)? {
                Some(identity) => Ok(identity),
                None => Err(format!("the engine of {} has not attached", dir.display())),
            })
        };

        Ok(Pair {
            args,
            parent: attached(&args.parent_control)?,
            child: attached(&args.child_control)?,
        })
    }

    /// Each engine holds exactly one link, to the other: dialled by the
    /// child, accepted by the parent.
    fn engines_link(&self) -> Result<EnginesLink, String> {
        let child_links = engine::links(&self.args.child_control)?;
        let parent_links = engine::links(&self.args.parent_control)?;

        let child_side = only_link(&child_links, &self.parent.machine_guid, "dialled")
            .map_err(|e| format!("the child's engine: {e}; it holds {child_links:?}"))?;
        let parent_side = only_link(&parent_links, &self.child.machine_guid, "accepted")
            .map_err(|e| format!("the parent's engine: {e}; it holds {parent_links:?}"))?;
        Ok((child_side.since, parent_side.since))
    }

    /// The engines' link while links dialled by hand may still be closing on
    /// the parent: only the link between the two engines is looked at.
    fn engines_link_among_others(&self) -> Result<EnginesLink, String> {
        let child_links = engine::links(&self.args.child_control)?;
        let parent_links = engine::links(&self.args.parent_control)?;

        let child_side = only_link(&child_links, &self.parent.machine_guid, "dialled")?;
        let mut to_child = Vec::new();
        for link in &parent_links {
            if link.machine_guid == self.child.machine_guid {
                to_child.push(link.clone());
            }
        }
        let parent_side = only_link(&to_child, &self.child.machine_guid, "accepted")?;
        Ok((child_side.since, parent_side.since))
    }

    /// One `Echo` each way; each handler sees the other node.
    fn calls_both_ways(&self) -> Result<String, String> {
        let up = engine::echo_through(&self.args.child_control, &self.parent.machine_guid)?;
        expect_caller(&up, &self.child, "child").map_err(|e| format!("child to parent: {e}"))?;

        let down = engine::echo_through(&self.args.parent_control, &self.child.machine_guid)?;
        expect_caller(&down, &self.parent, "parent")
            .map_err(|e| format!("parent to child: {e}"))?;

        Ok(format!(
            "child to parent: request id {}; parent to child: request id {}",
            up.request_id, down.request_id
        ))
    }

    fn echo_up(&self) -> Result<(), String> {
        let up = engine::echo_through(&self.args.child_control, &self.parent.machine_guid)?;
        expect_caller(&up, &self.child, "child")
    }

    fn dial(
        &self,
        runtime: &tokio::runtime::Runtime,
        guid: &str,
        key: &str,
        tls: &TlsArgs,
    ) -> Dialled {
        runtime.block_on(dial_by_hand(
            &self.args.agent,
            guid,
            "probe-by-hand",
            key,
            tls,
        ))
    }
}

fn only_link<'l>(
    links: &'l [engine::Link],
    guid: &str,
    direction: &str,
) -> Result<&'l engine::Link, String> {
    match links {
        [link] if link.machine_guid == guid && link.direction == direction => Ok(link),
        [] => Err("no link".to_string()),
        [link] => Err(format!(
            "one link, {} to {}, expected {direction} to {guid}",
            link.direction, link.machine_guid
        )),
        _ => Err(format!("{} links, expected one", links.len())),
    }
}

fn expect_caller(seen: &engine::Echoed, caller: &Identity, direction: &str) -> Result<(), String> {
    let got = (
        seen.machine_guid.as_str(),
        seen.hostname.as_str(),
        seen.direction.as_str(),
    );
    let expected = (
        caller.machine_guid.as_str(),
        caller.hostname.as_str(),
        direction,
    );
    if got != expected {
        return Err(format!("the handler saw {got:?}, expected {expected:?}"));
    }
    if !is_uuid(&seen.request_id) {
        return Err(format!(
            "the request id {:?} is not a UUID",
            seen.request_id
        ));
    }
    Ok(())
}

type LinkCheck<'a> = (&'static str, Box<dyn Fn() -> Result<String, String> + 'a>);

fn run_checks(checks: Vec<LinkCheck>) -> usize {
    let mut failed = 0;
    for (name, run) in checks {
        match run() {
            Ok(detail) => {
                println!("PASS {name}");
                if !detail.is_empty() {
                    println!("  {detail}");
                }
            }
            Err(e) => {
                println!("FAIL {name}: {e}");
                failed += 1;
            }
        }
    }
    failed
}

fn exit_code(failed: usize) -> std::process::ExitCode {
    match failed {
        0 => std::process::ExitCode::SUCCESS,
        _ => std::process::ExitCode::FAILURE,
    }
}

// --------------------------------------------------------------------------------------------------------------------
// checks 30 to 35

/// The `link-check` command.
pub(crate) fn link_check(args: &LinkCheckArgs) -> std::process::ExitCode {
    let runtime = runtime();
    let pair_args = &args.pair;

    // 35 brackets every other check
    let stream_before = port_of(&pair_args.agent)
        .and_then(|port| crate::parents::stream_connection(args.child_pid, port));
    let pair = Pair::new(pair_args, IDENTITY_WAIT);
    let pair = &pair;
    let runtime = &runtime;
    let get = move || pair.as_ref().map_err(Clone::clone);

    let mut checks: Vec<LinkCheck> = vec![
        ("link-up", Box::new(move || link_up(get()?))),
        (
            "calls-both-ways",
            Box::new(move || get()?.calls_both_ways()),
        ),
        (
            "key-rules",
            Box::new(move || key_rules(get()?, runtime, args)),
        ),
        (
            "second-link-busy",
            Box::new(move || second_link_busy(get()?, runtime, args)),
        ),
    ];
    if pair_args.tls.tls {
        checks.push((
            "wrong-trust",
            Box::new(move || wrong_trust(get()?, runtime, args)),
        ));
    }
    if args.tls_required {
        checks.push((
            "tls-forced",
            Box::new(move || tls_forced(get()?, runtime, args)),
        ));
    }
    checks.push((
        "stream-unchanged",
        Box::new(move || stream_unchanged(args, &stream_before)),
    ));

    exit_code(run_checks(checks))
}

/// 30.
fn link_up(pair: &Pair) -> Result<String, String> {
    let args = pair.args;
    wait_until(LINK_UP_WAIT, || pair.engines_link())?;

    // the target the child's engine follows now, and how it speaks to the parent
    let child_log = read_log(&args.child_log)?;
    let Some(target) = child_log.lines().rev().find(|l| l.contains(TARGET_LINE)) else {
        return Err(format!(
            "no '{TARGET_LINE}' in {}",
            args.child_log.display()
        ));
    };
    let address = format!("address: {}", args.agent);
    let tls = format!("tls: {}", args.tls.tls);
    if !target.contains(&address) || !target.contains(&tls) {
        return Err(format!(
            "the child's target is not {address}, {tls}: {target}"
        ));
    }

    let loaded = count_lines(&args.parent_log, SERVING_TLS_LINE)? > 0;
    if loaded != args.tls.tls {
        return Err(format!(
            "'{SERVING_TLS_LINE}' in the parent's log: {loaded}, expected {}",
            args.tls.tls
        ));
    }

    Ok(format!(
        "child {} dialled parent {}; {tls}",
        pair.child.machine_guid, pair.parent.machine_guid
    ))
}

/// 32.
fn key_rules(
    pair: &Pair,
    runtime: &tokio::runtime::Runtime,
    args: &LinkCheckArgs,
) -> Result<String, String> {
    let tls = &pair.args.tls;
    let before = pair.engines_link()?;

    let wrong = crate::parents::random_uuid()?;
    let refused = [
        ("a wrong key", wrong.as_str()),
        ("the disabled key", args.key_disabled.as_str()),
        (
            "the key that does not allow the address",
            args.key_ip_not_allowed.as_str(),
        ),
    ];
    for (what, key) in refused {
        let guid = crate::parents::random_uuid()?;
        match pair.dial(runtime, &guid, key, tls) {
            Dialled::NotAdmitted => {}
            other => return Err(format!("{what}: {other}, expected not admitted")),
        }
        pair.echo_up().map_err(|e| format!("after {what}: {e}"))?;
    }

    let guid = crate::parents::random_uuid()?;
    match pair.dial(runtime, &guid, &args.key_valid, tls) {
        Dialled::Admitted(peer) if peer.machine_guid == pair.parent.machine_guid => {}
        other => return Err(format!("the valid key with another machine GUID: {other}")),
    }
    pair.echo_up()
        .map_err(|e| format!("after the valid key: {e}"))?;

    let after = pair.engines_link_among_others()?;
    if after != before {
        return Err(format!("the engines' link was {before:?}, now {after:?}"));
    }
    Ok("three keys not admitted, the valid key admitted beside the engines' link".to_string())
}

/// 33.
fn second_link_busy(
    pair: &Pair,
    runtime: &tokio::runtime::Runtime,
    args: &LinkCheckArgs,
) -> Result<String, String> {
    let before = pair.engines_link_among_others()?;

    match pair.dial(
        runtime,
        &pair.child.machine_guid,
        &args.key_valid,
        &pair.args.tls,
    ) {
        Dialled::Busy => {}
        other => return Err(format!("{other}, expected busy")),
    }
    pair.echo_up()?;

    let after = pair.engines_link_among_others()?;
    if after != before {
        return Err(format!("the engines' link was {before:?}, now {after:?}"));
    }
    Ok(String::new())
}

/// 34, wrong-trust.
fn wrong_trust(
    pair: &Pair,
    runtime: &tokio::runtime::Runtime,
    args: &LinkCheckArgs,
) -> Result<String, String> {
    let Some(other) = &args.other_ca_file else {
        return Err("--other-ca-file is required".to_string());
    };
    let log = &pair.args.parent_log;
    let failed_before = count_lines(log, HANDSHAKE_FAILED_LINE)?;

    let tls = TlsArgs {
        tls: true,
        ca_file: Some(other.clone()),
        no_verify: false,
    };
    let guid = crate::parents::random_uuid()?;
    let error = match pair.dial(runtime, &guid, &args.key_valid, &tls) {
        Dialled::TlsHandshake(e) if e.contains("certificate") => e,
        other => return Err(format!("{other}, expected a failed certificate check")),
    };

    // the acceptor's side of the same failure: its handshake failed too, so
    // it never read a hello
    wait_for_line(log, HANDSHAKE_FAILED_LINE, failed_before, LOG_WAIT)?;
    Ok(format!(
        "the dialler: TLS handshake failed: {error}; the parent's engine logged its handshake failure"
    ))
}

/// 34, tls-forced.
fn tls_forced(
    pair: &Pair,
    runtime: &tokio::runtime::Runtime,
    args: &LinkCheckArgs,
) -> Result<String, String> {
    let log = &pair.args.parent_log;
    let before = count_lines(log, TLS_REQUIRED_LINE)?;

    let plain = TlsArgs {
        tls: false,
        ca_file: None,
        no_verify: false,
    };
    let guid = crate::parents::random_uuid()?;
    match pair.dial(runtime, &guid, &args.key_valid, &plain) {
        Dialled::Closed => {}
        other => return Err(format!("{other}, expected the connection closed")),
    }
    wait_for_line(log, TLS_REQUIRED_LINE, before, LOG_WAIT)?;
    Ok(String::new())
}

/// 35.
fn stream_unchanged(
    args: &LinkCheckArgs,
    before: &Result<Vec<(u64, u16)>, String>,
) -> Result<String, String> {
    let before = before
        .clone()
        .map_err(|e| format!("before the checks: {e}"))?;
    let port = port_of(&args.pair.agent)?;
    let after = crate::parents::stream_connection(args.child_pid, port)
        .map_err(|e| format!("after the checks: {e}"))?;

    if before != after {
        return Err(format!(
            "the stream connections (inode, local port) were {before:?}, now {after:?}"
        ));
    }
    Ok(format!("(inode, local port): {after:?}"))
}

// --------------------------------------------------------------------------------------------------------------------
// checks 36 and 37

/// The `relink` command: link-up (waits for the engines' link), engine-restart
/// (36, after the caller restarted the parent's engine) and agent-restart (37,
/// around a restart of the parent agent).
pub(crate) fn relink(args: &RelinkArgs) -> std::process::ExitCode {
    let result = relink_check(args);
    match &result {
        Ok(detail) => {
            println!("PASS {}", args.name);
            println!("  {detail}");
        }
        Err(e) => println!("FAIL {}: {e}", args.name),
    }
    exit_code(usize::from(result.is_err()))
}

fn relink_check(args: &RelinkArgs) -> Result<String, String> {
    let start = Instant::now();
    let within = Duration::from_secs(args.within);
    let pair = Pair::new(&args.pair, within)?;

    if !args.agent_restart {
        let link = wait_until(within.saturating_sub(start.elapsed()), || {
            let link = pair.engines_link()?;
            match args.new_link_after {
                Some(old) if link.0 == old => {
                    Err("the child's engine still holds the old link".to_string())
                }
                _ => Ok(link),
            }
        })?;
        let linked = start.elapsed();
        let calls = pair.calls_both_ways()?;

        let mut detail = format!(
            "link {link:?} up {} ms after this check started",
            linked.as_millis()
        );
        if let Some(stopped) = args.stopped_at_ns {
            let since_stop = now_ns().saturating_sub(stopped) / 1_000_000;
            detail.push_str(&format!(
                ", about {since_stop} ms after the parent's engine was stopped"
            ));
        }
        detail.push_str(&format!("; {calls}"));
        return Ok(detail);
    }

    let Some(key) = &args.key_valid else {
        return Err("--key-valid is required with --agent-restart".to_string());
    };
    let old = pair.engines_link()?;
    let attached_before = count_lines(&args.pair.parent_log, ATTACHED_LINE)?;

    println!("restart the parent agent now");
    let prompted = Instant::now();
    wait_for_line(
        &args.pair.parent_log,
        ATTACHED_LINE,
        attached_before,
        within,
    )?;
    let attached = prompted.elapsed();

    let link = wait_until(within.saturating_sub(prompted.elapsed()), || {
        pair.engines_link()
    })?;
    let linked = prompted.elapsed();
    let calls = pair.calls_both_ways()?;

    // the agent hands the parent's engine connections again, and it asks the agent about keys
    let runtime = runtime();
    let guid = crate::parents::random_uuid()?;
    match pair.dial(&runtime, &guid, key, &args.pair.tls) {
        Dialled::Admitted(_) => {}
        other => {
            return Err(format!(
                "a dial by hand with the valid key after the restart: {other}"
            ));
        }
    }

    let same = match (link.0 == old.0, link.1 == old.1) {
        (true, true) => "the same link as before the restart",
        (false, false) => "a new link",
        _ => {
            return Err(format!(
                "only one engine holds a new link: {old:?} before, {link:?} after"
            ));
        }
    };
    Ok(format!(
        "{same} ({old:?} before, {link:?} after); the parent's engine attached again {} ms and \
         the link was checked {} ms after the prompt; {calls}; a dial by hand was admitted",
        attached.as_millis(),
        linked.as_millis()
    ))
}
