//! Checks 38 to 44: three engines (the `engine` command) on a chain of
//! agents, a parent, a child that streams to it and a grandchild that
//! streams to the child, and calls that the parent's engine makes to the
//! grandchild's through the child's. Links dialled by hand to the child's
//! agent try what a child of it must not do.
//!
//! The engines are started and stopped by the caller. Where a check needs an
//! engine or an agent stopped or started, it prints one line that says so
//! and waits: `stop the child's engine now`, `start the child's engine now`
//! (the script acts on these), `restart the child's agent now`,
//! `stop the child's agent now`, `start the child's agent now` (a person, or
//! the session that runs the agents, acts on these).

use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use netdata_engine_link::lab::pb as lab;

use crate::engine::{self, Echoed, Identity};
use crate::linkcheck::{TlsArgs, is_uuid, open_link, runtime, wait_until};

const IDENTITY_WAIT: Duration = Duration::from_secs(10);
const CHAIN_WAIT: Duration = Duration::from_secs(30);
pub(crate) const ENGINE_WAIT: Duration = Duration::from_secs(30);
const POLL: Duration = Duration::from_millis(50);
const CALL_DEADLINE: Duration = Duration::from_secs(5);
const CONNECT_TIMEOUT: Duration = Duration::from_secs(1);
/// Check 39: 64 messages of the largest `Count` payload a link allows, about
/// 4 MiB in all. A chunk adds at most 15 bytes to its payload (the sequence
/// number, 11; the payload's tag and length, 4), and a message on a link is
/// at most 65 536 bytes.
const STREAM_COUNT: u64 = 64;
const STREAM_SIZE: u32 = 65_521;
/// How often check 44 looks at the chain after the child came back.
const WATCH_EVERY: Duration = Duration::from_secs(2);

/// Lines the script acts on.
pub(crate) const STOP_CHILD_ENGINE: &str = "stop the child's engine now";
pub(crate) const START_CHILD_ENGINE: &str = "start the child's engine now";

/// The three engines of the chain.
#[derive(clap::Args)]
pub(crate) struct ChainArgs {
    /// The control directory of the parent agent's engine.
    #[arg(long)]
    pub(crate) parent_control: PathBuf,
    /// The control directory of the child agent's engine.
    #[arg(long)]
    pub(crate) child_control: PathBuf,
    /// The control directory of the grandchild agent's engine.
    #[arg(long)]
    pub(crate) grandchild_control: PathBuf,
}

#[derive(clap::Args)]
pub(crate) struct RouteCheckArgs {
    #[command(flatten)]
    chain: ChainArgs,
    /// The child agent's web port, host:port, where links are dialled by hand.
    #[arg(long)]
    child_agent: String,
    /// An enabled stream API key of the child agent.
    #[arg(long)]
    key_valid: String,
}

#[derive(clap::Args)]
pub(crate) struct RouteFollowArgs {
    #[command(flatten)]
    chain: ChainArgs,
    /// The limit from the prompt to the call that works again, in seconds.
    #[arg(long, default_value_t = 600)]
    within: u64,
}

#[derive(clap::Args)]
pub(crate) struct FailoverArgs {
    #[command(flatten)]
    chain: ChainArgs,
    /// The child agent's web port, host:port; it stops answering when the agent stops.
    #[arg(long)]
    child_agent: String,
    /// The parent agent's web port, host:port, the grandchild's second destination.
    #[arg(long)]
    parent_agent: String,
    /// The grandchild agent's process id, to see where it streams.
    #[arg(long)]
    grandchild_pid: u32,
    /// The limit for each wait, in seconds.
    #[arg(long, default_value_t = 600)]
    within: u64,
    /// How long to watch after the child came back, in seconds.
    #[arg(long, default_value_t = 120)]
    watch: u64,
}

// --------------------------------------------------------------------------------------------------------------------
// the chain

pub(crate) struct Chain<'a> {
    pub(crate) args: &'a ChainArgs,
    pub(crate) parent: Identity,
    pub(crate) child: Identity,
    pub(crate) grandchild: Identity,
}

impl<'a> Chain<'a> {
    /// The three engines once each has attached and the chain is linked: the
    /// child dialled the parent, the grandchild dialled the child, and the
    /// parent's table has the grandchild through the child.
    pub(crate) fn new(args: &'a ChainArgs) -> Result<Chain<'a>, String> {
        let chain = Chain {
            args,
            parent: attached(&args.parent_control)?,
            child: attached(&args.child_control)?,
            grandchild: attached(&args.grandchild_control)?,
        };
        wait_until(CHAIN_WAIT, || chain.linked())?;
        Ok(chain)
    }

    pub(crate) fn linked(&self) -> Result<(), String> {
        self.child_link()?;
        self.grandchild_link()?;
        self.expect_route()
    }

    /// The child's dialled link to the parent, held at both ends; its
    /// `since` on the child.
    fn child_link(&self) -> Result<u128, String> {
        let on_parent = engine::links(&self.args.parent_control)?;
        holds(&on_parent, &self.child.machine_guid, "accepted")
            .map_err(|e| format!("the parent's engine: {e}"))?;
        let on_child = engine::links(&self.args.child_control)?;
        holds(&on_child, &self.parent.machine_guid, "dialled")
            .map_err(|e| format!("the child's engine: {e}"))
    }

    /// The grandchild's dialled link to the child, held at both ends.
    fn grandchild_link(&self) -> Result<(), String> {
        let on_child = engine::links(&self.args.child_control)?;
        holds(&on_child, &self.grandchild.machine_guid, "accepted")
            .map_err(|e| format!("the child's engine: {e}"))?;
        let on_grandchild = engine::links(&self.args.grandchild_control)?;
        holds(&on_grandchild, &self.child.machine_guid, "dialled")
            .map_err(|e| format!("the grandchild's engine: {e}"))?;
        Ok(())
    }

    /// The parent's table has the child directly and the grandchild through
    /// the child; the child's has the grandchild directly.
    fn expect_route(&self) -> Result<(), String> {
        let (parent, child, grandchild) = (
            &self.parent.machine_guid,
            &self.child.machine_guid,
            &self.grandchild.machine_guid,
        );

        let on_parent = engine::hosts(&self.args.parent_control)?;
        expect_host(&on_parent, child, child, 1).map_err(|e| format!("the parent's table: {e}"))?;
        expect_host(&on_parent, grandchild, child, 2)
            .map_err(|e| format!("the parent's table: {e}"))?;
        let on_child = engine::hosts(&self.args.child_control)?;
        expect_host(&on_child, grandchild, grandchild, 1)
            .map_err(|e| format!("the child's table: {e}"))?;
        if find_host(&on_child, parent).is_some() {
            return Err("the child's table has the parent".to_string());
        }
        Ok(())
    }

    /// The parent's call to the grandchild, passed by the child.
    fn route_down(&self) -> Result<Echoed, String> {
        let seen = engine::echo_through(&self.args.parent_control, &self.grandchild.machine_guid)?;
        self.expect_passed(&seen)?;
        Ok(seen)
    }

    /// What the grandchild's handler sees of a call the child passed: the
    /// child as neighbour and as its parent, the parent as origin.
    fn expect_passed(&self, seen: &Echoed) -> Result<(), String> {
        let expected = (
            self.child.machine_guid.as_str(),
            self.child.hostname.as_str(),
            "parent",
            self.parent.machine_guid.as_str(),
            true,
        );
        expect_seen(seen, expected)
    }
}

pub(crate) fn attached(dir: &Path) -> Result<Identity, String> {
    wait_until(IDENTITY_WAIT, || match engine::identity(dir)? {
        Some(identity) => Ok(identity),
        None => Err(format!("the engine of {} has not attached", dir.display())),
    })
}

/// The one link to or from `guid` in `direction`; its `since`.
pub(crate) fn holds(links: &[engine::Link], guid: &str, direction: &str) -> Result<u128, String> {
    let mut found = Vec::new();
    for link in links {
        if link.machine_guid == guid && link.direction == direction {
            found.push(link.since);
        }
    }

    match found.as_slice() {
        [since] => Ok(*since),
        [] => Err(format!(
            "no {direction} link with {guid}; it holds {links:?}"
        )),
        _ => Err(format!("{} {direction} links with {guid}", found.len())),
    }
}

pub(crate) fn find_host<'h>(hosts: &'h [engine::Host], guid: &str) -> Option<&'h engine::Host> {
    hosts.iter().find(|host| host.machine_guid == guid)
}

pub(crate) fn expect_host(
    hosts: &[engine::Host],
    guid: &str,
    via: &str,
    hops: u32,
) -> Result<(), String> {
    let Some(host) = find_host(hosts, guid) else {
        return Err(format!("no host {guid}"));
    };
    let got = (host.via.as_deref(), host.hops);
    if got != (Some(via), hops) {
        return Err(format!(
            "host {guid}: via {:?} hops {}, expected via {via} hops {hops}",
            host.via, host.hops
        ));
    }
    Ok(())
}

/// The handler saw (neighbour, its hostname, direction, origin, passed), and
/// a request id that is a UUID.
pub(crate) fn expect_seen(
    seen: &Echoed,
    expected: (&str, &str, &str, &str, bool),
) -> Result<(), String> {
    let got = (
        seen.machine_guid.as_str(),
        seen.hostname.as_str(),
        seen.direction.as_str(),
        seen.origin.as_str(),
        seen.passed,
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

pub(crate) fn unreachable_text() -> String {
    netdata_engine_link::CallError::Unreachable.to_string()
}

/// The engine's `echo` ended unreachable.
fn expect_unreachable(dir: &Path, target: &str) -> Result<(), String> {
    match engine::echo_reply(dir, target)? {
        Err(reason) if reason == unreachable_text() => Ok(()),
        Err(reason) => Err(format!("{target}: {reason}, expected unreachable")),
        Ok(seen) => Err(format!("{target}: served ({seen:?}), expected unreachable")),
    }
}

fn verdict(number: u32, name: &str, result: Result<String, String>) -> bool {
    match result {
        Ok(detail) => {
            println!("PASS {number} {name}");
            if !detail.is_empty() {
                println!("  {detail}");
            }
            true
        }
        Err(e) => {
            println!("FAIL {number} {name}: {e}");
            false
        }
    }
}

pub(crate) fn exit_code(passed: bool) -> std::process::ExitCode {
    match passed {
        true => std::process::ExitCode::SUCCESS,
        false => std::process::ExitCode::FAILURE,
    }
}

pub(crate) fn secs(d: Duration) -> String {
    format!("{:.1} s", d.as_secs_f64())
}

// --------------------------------------------------------------------------------------------------------------------
// calls on a link dialled by hand

/// One `Echo` on `link` with the metadata keys given; what the handler saw,
/// or how the call failed. The outer error is the probe's own.
async fn echo_on(
    link: &netdata_engine_link::Link,
    target: Option<&str>,
    path: Option<&str>,
) -> Result<Result<lab::EchoReply, netdata_engine_link::CallError>, String> {
    let mut client = lab::lab_client::LabClient::new(link.channel());
    let mut request = tonic::Request::new(lab::EchoRequest {
        payload: b"by hand".to_vec().into(),
        delay_ms: 0,
    });
    request.set_timeout(CALL_DEADLINE);

    let metadata = request.metadata_mut();
    let keys = [
        (netdata_engine_link::TARGET_KEY, target),
        (netdata_engine_link::PATH_KEY, path),
    ];
    for (key, value) in keys {
        if let Some(value) = value {
            let value = value
                .parse()
                .map_err(|_| format!("{value:?} is not a metadata value"))?;
            metadata.insert(key, value);
        }
    }

    match client.echo(request).await {
        Ok(reply) => Ok(Ok(reply.into_inner())),
        Err(status) => Ok(Err(netdata_engine_link::CallError::from(status))),
    }
}

/// The call on `link` was refused by the far engine.
async fn expect_refused(
    link: &netdata_engine_link::Link,
    what: &str,
    target: Option<&str>,
    path: Option<&str>,
) -> Result<(), String> {
    match echo_on(link, target, path).await? {
        Err(netdata_engine_link::CallError::Refused(_)) => Ok(()),
        Err(e) => Err(format!("{what}: {e}, expected refused")),
        Ok(reply) => Err(format!(
            "{what}: served ({:?}), expected refused",
            reply.caller
        )),
    }
}

/// A call on `link` that names nobody is served by the far node itself.
pub(crate) async fn expect_served(
    link: &netdata_engine_link::Link,
    me: &str,
) -> Result<(), String> {
    let reply = echo_on(link, None, None)
        .await?
        .map_err(|e| format!("the call to the child itself: {e}"))?;
    let caller = reply.caller.unwrap_or_default();
    let direction = lab::caller::Direction::try_from(caller.direction);

    let got = (caller.machine_guid.as_str(), direction, caller.passed);
    let expected = (me, Ok(lab::caller::Direction::Child), false);
    if got != expected {
        return Err(format!(
            "the call to the child itself: the handler saw {got:?}, expected {expected:?}"
        ));
    }
    Ok(())
}

// --------------------------------------------------------------------------------------------------------------------
// checks 38 to 42

/// The `route-check` command.
pub(crate) fn route_check(args: &RouteCheckArgs) -> std::process::ExitCode {
    let runtime = runtime();
    let chain = Chain::new(&args.chain);
    let get = || chain.as_ref().map_err(Clone::clone);

    let mut passed = true;
    passed &= verdict(38, "route-down", get().and_then(route_down));
    passed &= verdict(39, "route-stream", get().and_then(route_stream));
    passed &= verdict(40, "route-unreachable", get().and_then(route_unreachable));
    let no_way_up = get().and_then(|chain| runtime.block_on(no_way_up(chain, args)));
    passed &= verdict(41, "no-way-up", no_way_up);
    let impostor = get().and_then(|chain| runtime.block_on(impostor(chain, args)));
    passed &= verdict(42, "impostor", impostor);
    exit_code(passed)
}

/// 38.
fn route_down(chain: &Chain) -> Result<String, String> {
    chain.expect_route()?;
    let seen = chain.route_down()?;

    // a direct call to the child, for contrast: not passed
    let direct = engine::echo_through(&chain.args.parent_control, &chain.child.machine_guid)?;
    let expected = (
        chain.parent.machine_guid.as_str(),
        chain.parent.hostname.as_str(),
        "parent",
        chain.parent.machine_guid.as_str(),
        false,
    );
    expect_seen(&direct, expected).map_err(|e| format!("the direct call to the child: {e}"))?;

    Ok(format!(
        "the grandchild {} saw neighbour {} (its parent), origin {}, passed, request id {}; \
         the parent's table has it via the child with hops 2, the child's directly",
        chain.grandchild.machine_guid, seen.machine_guid, seen.origin, seen.request_id
    ))
}

/// 39.
fn route_stream(chain: &Chain) -> Result<String, String> {
    let counted = engine::count_through(
        &chain.args.parent_control,
        &chain.grandchild.machine_guid,
        STREAM_COUNT,
        STREAM_SIZE,
    )?;

    let bytes = STREAM_COUNT * u64::from(STREAM_SIZE);
    let got = (
        counted.messages,
        counted.bytes,
        counted.complete,
        counted.in_order,
    );
    if got != (STREAM_COUNT, bytes, true, true) {
        return Err(format!(
            "(messages, bytes, complete, in order) {got:?}, expected ({STREAM_COUNT}, {bytes}, true, true)"
        ));
    }
    // and the route the stream took is still the one through the child
    chain.route_down()?;

    Ok(format!(
        "{} messages, {} bytes, complete and in order, in {} ms",
        counted.messages, counted.bytes, counted.millis
    ))
}

/// 40.
fn route_unreachable(chain: &Chain) -> Result<String, String> {
    let args = chain.args;
    let grandchild = &chain.grandchild.machine_guid;

    let unknown = crate::parents::random_uuid()?;
    expect_unreachable(&args.parent_control, &unknown)
        .map_err(|e| format!("an unknown node: {e}"))?;
    chain.route_down()?;

    println!("{STOP_CHILD_ENGINE}");
    let prompted = Instant::now();
    wait_until(ENGINE_WAIT, || {
        match engine::identity(&args.child_control) {
            Err(_) => Ok(()),
            Ok(_) => Err("the child's engine still answers".to_string()),
        }
    })?;
    // its link is gone at the parent, so no call can be on it
    wait_until(ENGINE_WAIT, || {
        let links = engine::links(&args.parent_control)?;
        match holds(&links, &chain.child.machine_guid, "accepted") {
            Err(_) => Ok(()),
            Ok(_) => Err("the parent's engine still holds the child's link".to_string()),
        }
    })?;
    let stopped = prompted.elapsed();

    let hosts = engine::hosts(&args.parent_control)?;
    expect_host(&hosts, grandchild, &chain.child.machine_guid, 2)
        .map_err(|e| format!("with the child's engine stopped, the parent's table: {e}"))?;
    expect_unreachable(&args.parent_control, grandchild)
        .map_err(|e| format!("with the child's engine stopped: {e}"))?;

    println!("{START_CHILD_ENGINE}");
    let restarted = Instant::now();
    attached(&args.child_control)?;
    let seen = wait_until(ENGINE_WAIT, || chain.route_down())?;

    Ok(format!(
        "an unknown node unreachable; with the child's engine stopped ({} after the prompt) the \
         grandchild unreachable while in the parent's table; reached again {} after the prompt to \
         start the engine (request id {})",
        secs(stopped),
        secs(restarted.elapsed()),
        seen.request_id
    ))
}

/// 41.
async fn no_way_up(chain: &Chain<'_>, args: &RouteCheckArgs) -> Result<String, String> {
    let me = crate::parents::random_uuid()?;
    let link = match open_link(
        &args.child_agent,
        &me,
        "probe-by-hand",
        &args.key_valid,
        &TlsArgs::plaintext(),
    )
    .await
    {
        Ok(link) if link.peer().machine_guid == chain.child.machine_guid => link,
        Ok(link) => return Err(format!("the dial reached {}", link.peer().machine_guid)),
        Err(dialled) => return Err(format!("the dial by hand: {dialled}")),
    };

    let path = format!("{},{me}", chain.parent.machine_guid);
    let result = async {
        expect_refused(
            &link,
            "the call that names the parent",
            Some(&chain.parent.machine_guid),
            None,
        )
        .await?;
        expect_refused(
            &link,
            "the call that names the grandchild",
            Some(&chain.grandchild.machine_guid),
            None,
        )
        .await?;
        expect_refused(&link, "the call with a path", None, Some(&path)).await?;
        expect_served(&link, &me).await
    }
    .await;
    link.close();
    result?;

    Ok(
        "as a child of the child's engine: the calls naming the parent and the grandchild and the \
        call with a path refused; the call to the child itself served"
            .to_string(),
    )
}

/// 42.
async fn impostor(chain: &Chain<'_>, args: &RouteCheckArgs) -> Result<String, String> {
    let before = chain.child_link()?;
    let parent = &chain.parent.machine_guid;

    let link = match open_link(
        &args.child_agent,
        parent,
        "probe-impostor",
        &args.key_valid,
        &TlsArgs::plaintext(),
    )
    .await
    {
        Ok(link) => link,
        Err(dialled) => return Err(format!("the impostor's dial: {dialled}, expected admitted")),
    };

    let result = async {
        let links = engine::links(&chain.args.child_control)?;
        let dialled =
            holds(&links, parent, "dialled").map_err(|e| format!("the child's engine: {e}"))?;
        if dialled != before {
            return Err(format!(
                "the child's dialled link to the parent was {before}, now {dialled}"
            ));
        }
        holds(&links, parent, "accepted").map_err(|e| format!("the child's engine: {e}"))?;

        expect_refused(
            &link,
            "the impostor's call that names the grandchild",
            Some(&chain.grandchild.machine_guid),
            None,
        )
        .await?;
        let seen = chain
            .route_down()
            .map_err(|e| format!("the real parent's call: {e}"))?;
        Ok(seen)
    }
    .await;
    link.close();
    let seen = result?;

    // the dialled link outlived the impostor too
    let after = chain.child_link()?;
    if after != before {
        return Err(format!(
            "the child's dialled link to the parent was {before}, now {after}"
        ));
    }

    Ok(format!(
        "admitted as {parent}; the child's engine held both links, its dialled one the same \
         (since {before}); the impostor's call to the grandchild refused; the real parent's call \
         passed (request id {})",
        seen.request_id
    ))
}

// --------------------------------------------------------------------------------------------------------------------
// check 43

/// The `route-follow` command.
pub(crate) fn route_follow(args: &RouteFollowArgs) -> std::process::ExitCode {
    let result = Chain::new(&args.chain).and_then(|chain| follow(&chain, args));
    exit_code(verdict(43, "route-follow", result))
}

fn follow(chain: &Chain, args: &RouteFollowArgs) -> Result<String, String> {
    let within = Duration::from_secs(args.within);
    let dir = &chain.args.parent_control;
    let (child, grandchild) = (&chain.child.machine_guid, &chain.grandchild.machine_guid);
    chain.route_down()?;

    println!("restart the child's agent now");
    let prompted = Instant::now();

    // when each host was first seen gone from the parent's table
    let (mut child_gone, mut grandchild_gone) = (None, None);
    let back = wait_until(within, || {
        let hosts = engine::hosts(dir)?;
        let now = prompted.elapsed();
        let child_now = find_host(&hosts, child).is_some();
        let grandchild_now = find_host(&hosts, grandchild).is_some();
        if !child_now && child_gone.is_none() {
            child_gone = Some(now);
        }
        if !grandchild_now && grandchild_gone.is_none() {
            grandchild_gone = Some(now);
        }

        match (child_gone, grandchild_gone) {
            (Some(c), Some(g)) => {
                expect_host(&hosts, child, child, 1)?;
                expect_host(&hosts, grandchild, child, 2)?;
                Ok((c, g, now))
            }
            _ => Err("both hosts have not gone yet".to_string()),
        }
    });
    let (child_gone, grandchild_gone, back) = back?;
    let seen = wait_until(within.saturating_sub(prompted.elapsed()), || {
        chain.route_down()
    })?;
    let called = prompted.elapsed();

    Ok(format!(
        "after the prompt: the child's host gone at {}, the grandchild's at {}, both back with the \
         same next hops at {}, the call to the grandchild passed again at {} (request id {})",
        secs(child_gone),
        secs(grandchild_gone),
        secs(back),
        secs(called),
        seen.request_id
    ))
}

// --------------------------------------------------------------------------------------------------------------------
// check 44

/// The `failover` command.
pub(crate) fn failover(args: &FailoverArgs) -> std::process::ExitCode {
    let result = Chain::new(&args.chain).and_then(|chain| fail_over(&chain, args));
    exit_code(verdict(44, "failover", result))
}

pub(crate) fn answers(agent: &str) -> bool {
    let Ok(addr) = agent.parse::<std::net::SocketAddr>() else {
        return false;
    };
    std::net::TcpStream::connect_timeout(&addr, CONNECT_TIMEOUT).is_ok()
}

pub(crate) fn port(agent: &str) -> Result<u16, String> {
    agent
        .rsplit_once(':')
        .and_then(|(_, port)| port.parse().ok())
        .ok_or_else(|| format!("no port in {agent}"))
}

/// Where the grandchild's agent streams: the agent ports it holds an
/// established connection to.
pub(crate) fn streams_to(pid: u32, ports: &[(&str, u16)]) -> String {
    let mut to = Vec::new();
    for (name, port) in ports {
        if crate::parents::stream_connection(pid, *port).is_ok() {
            to.push(*name);
        }
    }

    match to.is_empty() {
        true => "nowhere".to_string(),
        false => to.join(" and "),
    }
}

/// Asks for the child's agent to start and waits until it answers, then
/// asks for the child's engine to start and waits until it attached; the
/// moment the agent answered.
pub(crate) fn start_child(
    child_agent: &str,
    child_control: &Path,
    within: Duration,
) -> Result<Instant, String> {
    println!("start the child's agent now");
    wait_until(within, || match answers(child_agent) {
        true => Ok(()),
        false => Err("the child's agent does not answer yet".to_string()),
    })?;
    let back = Instant::now();
    println!("the child's agent answers");
    println!("{START_CHILD_ENGINE}");
    attached(child_control)?;
    Ok(back)
}

/// A node that moves to a new parent after its parent stopped, agent and
/// engine (checks 44, 45 and 47).
pub(crate) struct Move<'a> {
    /// The old parent agent's web port, host:port; it stops answering when
    /// the agent stops.
    pub(crate) old_agent: &'a str,
    /// The old parent agent's port, where the node's agent streams before
    /// the move.
    pub(crate) old_port: u16,
    /// The new parent's engine, which calls the node.
    pub(crate) parent_control: &'a Path,
    pub(crate) parent: &'a Identity,
    /// The new parent agent's port, where the node's agent streams after the move.
    pub(crate) parent_port: u16,
    pub(crate) node_control: &'a Path,
    pub(crate) node: &'a Identity,
    /// The node agent's process id, to see where it streams.
    pub(crate) node_pid: u32,
}

/// The steps of a move, each from the prompt to stop the old parent's agent.
pub(crate) struct Moved {
    /// The node's agent no longer streams to the old parent.
    lost: Duration,
    /// The old parent's agent stopped answering on its web port.
    silent: Duration,
    /// The node's agent streams to the new parent.
    streamed: Duration,
    /// The node's engine holds a dialled link to the new parent's.
    linked: Duration,
    /// The new parent's table has the node as a direct child.
    tabled: Duration,
    /// The first direct call from the new parent's engine worked.
    called: Duration,
    /// Calls the old parent's engine passed from the prompt until it stopped.
    passed_before: u32,
}

impl Moved {
    /// `at` in seconds from the moment the node's stream to the old parent
    /// was seen gone, signed.
    pub(crate) fn after_loss(&self, at: Duration) -> String {
        let delta = at.as_secs_f64() - self.lost.as_secs_f64();
        format!("{delta:+.2} s")
    }

    /// The steps in words, `old` and `new` naming the two parents.
    pub(crate) fn describe(&self, node: &str, old: &str, new: &str) -> String {
        format!(
            "from the moment {node}'s stream to {old} was seen gone: {old}'s agent stopped \
             answering at {}, {node}'s agent streams to {new} at {}, its engine holds a dialled \
             link to {new}'s at {}, {new}'s table has it as a direct child at {}, the first direct \
             call from {new}'s engine works at {}; {} calls were passed by {old}'s engine from the \
             prompt until it stopped",
            self.after_loss(self.silent),
            self.after_loss(self.streamed),
            self.after_loss(self.linked),
            self.after_loss(self.tabled),
            self.after_loss(self.called),
            self.passed_before
        )
    }
}

impl Move<'_> {
    /// Asks for the old parent's agent to stop and, once it stopped
    /// answering, for its engine to stop; waits for every step of the move,
    /// up to `within` from the prompt. The steps are watched from the prompt
    /// on, since the node's agent can move before the old parent's web port
    /// closes.
    pub(crate) fn measure(&self, within: Duration) -> Result<Moved, String> {
        let (parent, node) = (&self.parent.machine_guid, &self.node.machine_guid);
        println!("stop the child's agent now");
        let prompted = Instant::now();

        // The first call that works on the new route, measured on a thread of
        // its own, since one attempt can wait for a link. Until the script has
        // stopped the old parent's engine, a call can still be passed by it,
        // from the agent's last table: those are counted, not taken as the new
        // route.
        let first_call: Arc<Mutex<Option<(Duration, Echoed)>>> = Arc::default();
        let passed_before = Arc::new(Mutex::new(0u32));
        let caller = {
            let (first_call, passed_before) = (first_call.clone(), passed_before.clone());
            let dir = self.parent_control.to_path_buf();
            let target = node.clone();
            std::thread::spawn(move || {
                while prompted.elapsed() < within {
                    match engine::echo_reply(&dir, &target) {
                        Ok(Ok(seen)) if seen.passed => {
                            *passed_before.lock().unwrap_or_else(|e| e.into_inner()) += 1;
                        }
                        Ok(Ok(seen)) => {
                            *first_call.lock().unwrap_or_else(|e| e.into_inner()) =
                                Some((prompted.elapsed(), seen));
                            return;
                        }
                        _ => {}
                    }
                    std::thread::sleep(POLL);
                }
            })
        };

        let (mut lost, mut silent) = (None, None);
        let (mut streamed, mut linked, mut tabled) = (None, None, None);
        let steps = wait_until(within, || {
            let now = prompted.elapsed();
            if lost.is_none()
                && crate::parents::stream_connection(self.node_pid, self.old_port).is_err()
            {
                lost = Some(now);
            }
            if silent.is_none() && !answers(self.old_agent) {
                silent = Some(now);
                println!("the child's agent stopped answering");
                println!("{STOP_CHILD_ENGINE}");
            }
            if streamed.is_none()
                && crate::parents::stream_connection(self.node_pid, self.parent_port).is_ok()
            {
                streamed = Some(now);
            }
            if linked.is_none() {
                let links = engine::links(self.node_control)?;
                if holds(&links, parent, "dialled").is_ok() {
                    linked = Some(now);
                }
            }
            if tabled.is_none() {
                let hosts = engine::hosts(self.parent_control)?;
                if expect_host(&hosts, node, node, 1).is_ok() {
                    tabled = Some(now);
                }
            }
            match (lost, silent, streamed, linked, tabled) {
                (Some(l), Some(q), Some(s), Some(k), Some(t)) => Ok((l, q, s, k, t)),
                _ => Err(format!(
                    "stream to the old parent gone {lost:?}, the old parent's agent silent \
                     {silent:?}, stream to the new parent {streamed:?}, link to the new parent \
                     {linked:?}, direct in the new parent's table {tabled:?} (from the prompt)"
                )),
            }
        });
        let _ = caller.join();
        let (lost, silent, streamed, linked, tabled) = steps?;
        let Some((called, seen)) = first_call.lock().unwrap_or_else(|e| e.into_inner()).clone()
        else {
            return Err(format!(
                "no direct call from {}'s engine to {} worked within {within:?} of the prompt",
                self.parent.hostname, self.node.hostname
            ));
        };
        let expected = (
            parent.as_str(),
            self.parent.hostname.as_str(),
            "parent",
            parent.as_str(),
            false,
        );
        expect_seen(&seen, expected).map_err(|e| format!("the first call after the stop: {e}"))?;

        let passed_before = *passed_before.lock().unwrap_or_else(|e| e.into_inner());
        Ok(Moved {
            lost,
            silent,
            streamed,
            linked,
            tabled,
            called,
            passed_before,
        })
    }
}

fn fail_over(chain: &Chain, args: &FailoverArgs) -> Result<String, String> {
    let within = Duration::from_secs(args.within);
    let parent_port = port(&args.parent_agent)?;
    let ports = [
        ("the child", port(&args.child_agent)?),
        ("the parent", parent_port),
    ];

    let streams = streams_to(args.grandchild_pid, &ports);
    if streams != "the child" {
        return Err(format!(
            "before the stop the grandchild streams to {streams}, expected the child"
        ));
    }
    chain.route_down()?;

    let moved = Move {
        old_agent: &args.child_agent,
        old_port: port(&args.child_agent)?,
        parent_control: &chain.args.parent_control,
        parent: &chain.parent,
        parent_port,
        node_control: &chain.args.grandchild_control,
        node: &chain.grandchild,
        node_pid: args.grandchild_pid,
    }
    .measure(within)?;
    let mut report = moved.describe("the grandchild", "the child", "the parent");

    let back = start_child(&args.child_agent, &chain.args.child_control, within)?;

    // what the chain looks like while the child is back, one line per change
    let watch = Duration::from_secs(args.watch);
    let mut last = String::new();
    let mut changes = 0;
    let mut works = false;
    while back.elapsed() < watch {
        let (state, call) = look(chain, args, &ports);
        works = call;
        if state != last {
            println!(
                "  at {} after the child answered: {state}",
                secs(back.elapsed())
            );
            changes += 1;
            last = state;
        }
        std::thread::sleep(WATCH_EVERY);
    }
    if !works {
        return Err(format!(
            "{report}; with the child back, the last call to the grandchild failed: {last}"
        ));
    }

    report.push_str(&format!(
        "; with the child back for {} ({changes} states, printed above), at the end: {last}",
        secs(watch)
    ));
    Ok(report)
}

/// One look at the chain: where the grandchild streams, the links of each
/// engine, the grandchild in the parent's table, and a call to it; whether
/// the call worked.
fn look(chain: &Chain, args: &FailoverArgs, ports: &[(&str, u16)]) -> (String, bool) {
    let names = [
        (chain.parent.machine_guid.as_str(), "parent"),
        (chain.child.machine_guid.as_str(), "child"),
        (chain.grandchild.machine_guid.as_str(), "grandchild"),
    ];
    let name = |guid: &str| {
        for (g, n) in names {
            if g == guid {
                return n.to_string();
            }
        }
        guid.to_string()
    };

    let mut parts = vec![format!(
        "the grandchild streams to {}",
        streams_to(args.grandchild_pid, ports)
    )];

    let engines = [
        ("parent", &chain.args.parent_control),
        ("child", &chain.args.child_control),
        ("grandchild", &chain.args.grandchild_control),
    ];
    for (who, dir) in engines {
        let links = match engine::links(dir) {
            Ok(links) => {
                let mut held = Vec::new();
                for link in links {
                    held.push(format!("{} {}", link.direction, name(&link.machine_guid)));
                }
                held.sort();
                held.join(", ")
            }
            Err(e) => format!("no answer ({e})"),
        };
        parts.push(format!("{who}'s links [{links}]"));
    }

    let entry = match engine::hosts(&chain.args.parent_control) {
        Ok(hosts) => match find_host(&hosts, &chain.grandchild.machine_guid) {
            Some(host) => format!(
                "via {} hops {}",
                host.via
                    .as_deref()
                    .map(name)
                    .unwrap_or_else(|| "-".to_string()),
                host.hops
            ),
            None => "absent".to_string(),
        },
        Err(e) => format!("no answer ({e})"),
    };
    parts.push(format!("the grandchild in the parent's table: {entry}"));

    let (call, works) =
        match engine::echo_reply(&chain.args.parent_control, &chain.grandchild.machine_guid) {
            Ok(Ok(seen)) => {
                let how = match seen.passed {
                    true => format!("passed by the {}", name(&seen.machine_guid)),
                    false => "direct".to_string(),
                };
                (format!("works ({how})"), true)
            }
            Ok(Err(reason)) => (format!("fails ({reason})"), false),
            Err(e) => (format!("no answer ({e})"), false),
        };
    parts.push(format!("a call to the grandchild {call}"));
    (parts.join("; "), works)
}
