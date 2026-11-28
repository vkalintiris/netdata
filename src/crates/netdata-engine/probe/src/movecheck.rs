//! Checks 45 to 47: a grandchild that moves to a parent that did not receive
//! it before (45, `failover-independent`), two parents that stream to each
//! other (46, `two-parents`), and a grandchild that moves between those two
//! (47, `two-parents-failover`).
//!
//! The caller sets the agents' topology and starts and stops the engines (the
//! `engine` command). Where a check needs the child stopped or started it
//! prints the lines of check 44 and waits: `stop the child's agent now`,
//! `start the child's agent now` (a person, or the session that runs the
//! agents, acts on these), `stop the child's engine now`,
//! `start the child's engine now` (the script acts on these).
//!
//! Every check prints one `PASS <number> <name>` or `FAIL <number> <name>: ...`
//! line, then its detail lines, also when it fails.

use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use crate::engine::{self, Echoed, Identity};
use crate::linkcheck::wait_until;
use crate::routecheck::{
    Move, attached, exit_code, expect_host, expect_seen, find_host, holds, port, secs, start_child,
    streams_to,
};

/// Until the engines are linked and the tables have the routes, at start.
const SETUP_WAIT: Duration = Duration::from_secs(60);
/// How often the hold of check 46 and the watch of check 47 look.
const LOOK_EVERY: Duration = Duration::from_secs(1);

/// Checks 45 and 47: the grandchild streams to the child and has a second
/// destination; the child stops.
#[derive(clap::Args)]
pub(crate) struct MoveArgs {
    /// The control directory of the child agent's engine, the grandchild's first destination.
    #[arg(long)]
    child_control: PathBuf,
    /// The control directory of the engine of the grandchild's second destination.
    #[arg(long)]
    second_control: PathBuf,
    /// The control directory of the grandchild agent's engine.
    #[arg(long)]
    grandchild_control: PathBuf,
    /// The child agent's web port, host:port; it stops answering when the agent stops.
    #[arg(long)]
    child_agent: String,
    /// The web port, host:port, of the grandchild's second destination.
    #[arg(long)]
    second_agent: String,
    /// The grandchild agent's process id, to see where it streams.
    #[arg(long)]
    grandchild_pid: u32,
    /// The limit for each wait, in seconds.
    #[arg(long, default_value_t = 600)]
    within: u64,
}

/// Check 46: the parent and the child stream to each other.
#[derive(clap::Args)]
pub(crate) struct TwoParentsArgs {
    /// The control directory of the parent agent's engine.
    #[arg(long)]
    parent_control: PathBuf,
    /// The control directory of the child agent's engine.
    #[arg(long)]
    child_control: PathBuf,
    /// The control directory of the grandchild agent's engine.
    #[arg(long)]
    grandchild_control: PathBuf,
    /// The parent agent's web port, host:port.
    #[arg(long)]
    parent_agent: String,
    /// The child agent's web port, host:port.
    #[arg(long)]
    child_agent: String,
    /// The parent agent's process id.
    #[arg(long)]
    parent_pid: u32,
    /// The child agent's process id.
    #[arg(long)]
    child_pid: u32,
    /// The grandchild agent's process id.
    #[arg(long)]
    grandchild_pid: u32,
    /// How long both engines must keep the same two links, in seconds.
    #[arg(long, default_value_t = 30)]
    hold: u64,
}

// --------------------------------------------------------------------------------------------------------------------
// shared

/// The verdict line, then the detail lines.
pub(crate) fn report(
    number: u32,
    name: &str,
    result: Result<(), String>,
    detail: &[String],
) -> bool {
    let passed = match result {
        Ok(()) => {
            println!("PASS {number} {name}");
            true
        }
        Err(e) => {
            println!("FAIL {number} {name}: {e}");
            false
        }
    };
    for line in detail {
        println!("  {line}");
    }
    passed
}

/// The engines of a check, to name a machine GUID by its agent's hostname.
struct Names<'a>(Vec<&'a Identity>);

impl Names<'_> {
    fn of(&self, guid: &str) -> String {
        for identity in &self.0 {
            if identity.machine_guid == guid {
                return identity.hostname.clone();
            }
        }
        guid.to_string()
    }

    /// An engine's table, one host after the other.
    fn table(&self, dir: &Path) -> String {
        let hosts = match engine::hosts(dir) {
            Ok(hosts) => hosts,
            Err(e) => return format!("no answer ({e})"),
        };
        if hosts.is_empty() {
            return "empty".to_string();
        }

        let mut entries = Vec::new();
        for host in hosts {
            let via = match host.via.as_deref() {
                Some(via) => self.of(via),
                None => "-".to_string(),
            };
            entries.push(format!(
                "{} via {via} hops {}",
                self.of(&host.machine_guid),
                host.hops
            ));
        }
        entries.join(", ")
    }

    /// An engine's links, sorted.
    fn links(&self, dir: &Path) -> String {
        let links = match engine::links(dir) {
            Ok(links) => links,
            Err(e) => return format!("no answer ({e})"),
        };

        let mut held = Vec::new();
        for link in links {
            held.push(format!(
                "{} {}",
                link.direction,
                self.of(&link.machine_guid)
            ));
        }
        held.sort();
        format!("[{}]", held.join(", "))
    }
}

/// An engine's own host is never in its table.
fn own_host_absent(dir: &Path, me: &Identity) -> Result<(), String> {
    let hosts = engine::hosts(dir)?;
    match find_host(&hosts, &me.machine_guid) {
        Some(host) => Err(format!(
            "{}'s table has its own host (via {:?} hops {})",
            me.hostname, host.via, host.hops
        )),
        None => Ok(()),
    }
}

/// What the handler of a direct call saw: `caller` as its neighbour and its
/// parent, and as the origin.
fn expect_direct_from_parent(seen: &Echoed, caller: &Identity) -> Result<(), String> {
    let guid = caller.machine_guid.as_str();
    expect_seen(
        seen,
        (guid, caller.hostname.as_str(), "parent", guid, false),
    )
}

// --------------------------------------------------------------------------------------------------------------------
// check 45

/// The `failover-independent` command.
pub(crate) fn failover_independent(args: &MoveArgs) -> std::process::ExitCode {
    let mut detail = Vec::new();
    let result = independent(args, &mut detail);
    exit_code(report(45, "failover-independent", result, &detail))
}

fn independent(args: &MoveArgs, detail: &mut Vec<String>) -> Result<(), String> {
    let within = Duration::from_secs(args.within);
    let child = attached(&args.child_control)?;
    let second = attached(&args.second_control)?;
    let grandchild = attached(&args.grandchild_control)?;
    let names = Names(vec![&child, &second, &grandchild]);
    let gc = &grandchild.machine_guid;
    let second_port = port(&args.second_agent)?;
    let ports = [
        (child.hostname.as_str(), port(&args.child_agent)?),
        (second.hostname.as_str(), second_port),
    ];

    let streams = streams_to(args.grandchild_pid, &ports);
    if streams != child.hostname {
        return Err(format!(
            "before the stop the grandchild streams to {streams}, expected {}",
            child.hostname
        ));
    }
    wait_until(SETUP_WAIT, || {
        let links = engine::links(&args.grandchild_control)?;
        holds(&links, &child.machine_guid, "dialled")
            .map_err(|e| format!("the grandchild's engine: {e}"))?;
        let hosts = engine::hosts(&args.child_control)?;
        expect_host(&hosts, gc, gc, 1).map_err(|e| format!("the child's table: {e}"))
    })?;

    // independent: the second destination does not receive the grandchild
    let hosts = engine::hosts(&args.second_control)?;
    if let Some(host) = find_host(&hosts, gc) {
        return Err(format!(
            "before the stop {}'s table has the grandchild (via {:?} hops {})",
            second.hostname, host.via, host.hops
        ));
    }
    detail.push(format!(
        "before the stop: the grandchild streams to {streams}; {}'s table: {}; {}'s table: {}",
        child.hostname,
        names.table(&args.child_control),
        second.hostname,
        names.table(&args.second_control)
    ));

    let moved = Move {
        old_agent: &args.child_agent,
        old_port: port(&args.child_agent)?,
        parent_control: &args.second_control,
        parent: &second,
        parent_port: second_port,
        node_control: &args.grandchild_control,
        node: &grandchild,
        node_pid: args.grandchild_pid,
    }
    .measure(within)?;
    detail.push(moved.describe("the grandchild", &child.hostname, &second.hostname));
    detail.push(format!(
        "after the move: the grandchild streams to {}; its engine's links {}; {}'s table: {}",
        streams_to(args.grandchild_pid, &ports),
        names.links(&args.grandchild_control),
        second.hostname,
        names.table(&args.second_control)
    ));
    Ok(())
}

// --------------------------------------------------------------------------------------------------------------------
// check 46

/// The `two-parents` command.
pub(crate) fn two_parents(args: &TwoParentsArgs) -> std::process::ExitCode {
    let mut detail = Vec::new();
    let result = pair(args, &mut detail);
    exit_code(report(46, "two-parents", result, &detail))
}

/// The two links of one engine with the other, by their `since`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Both {
    dialled: u128,
    accepted: u128,
}

fn both(dir: &Path, me: &Identity, other: &Identity) -> Result<Both, String> {
    let links = engine::links(dir)?;
    let dialled = holds(&links, &other.machine_guid, "dialled");
    let accepted = holds(&links, &other.machine_guid, "accepted");
    match (dialled, accepted) {
        (Ok(dialled), Ok(accepted)) => Ok(Both { dialled, accepted }),
        (Err(e), _) | (_, Err(e)) => Err(format!("{}'s engine: {e}", me.hostname)),
    }
}

/// The established stream connections of an agent to a port: how many.
fn connections(pid: u32, port: u16) -> usize {
    crate::parents::stream_connection(pid, port).map_or(0, |owned| owned.len())
}

/// Both pairs of links held, each parent with the other as a direct child in
/// its table, and the parent's table with the grandchild through the child.
pub(crate) fn pair_linked(
    parent: (&Path, &Identity),
    child: (&Path, &Identity),
    grandchild: &Identity,
) -> Result<(Both, Both), String> {
    let on_parent = both(parent.0, parent.1, child.1)?;
    let on_child = both(child.0, child.1, parent.1)?;

    let (p, c, gc) = (
        &parent.1.machine_guid,
        &child.1.machine_guid,
        &grandchild.machine_guid,
    );
    let hosts = engine::hosts(parent.0)?;
    expect_host(&hosts, c, c, 1).map_err(|e| format!("{}'s table: {e}", parent.1.hostname))?;
    expect_host(&hosts, gc, c, 2).map_err(|e| format!("{}'s table: {e}", parent.1.hostname))?;
    let hosts = engine::hosts(child.0)?;
    expect_host(&hosts, p, p, 1).map_err(|e| format!("{}'s table: {e}", child.1.hostname))?;
    Ok((on_parent, on_child))
}

fn pair(args: &TwoParentsArgs, detail: &mut Vec<String>) -> Result<(), String> {
    let parent = attached(&args.parent_control)?;
    let child = attached(&args.child_control)?;
    let grandchild = attached(&args.grandchild_control)?;
    let names = Names(vec![&parent, &child, &grandchild]);
    let (parent_port, child_port) = (port(&args.parent_agent)?, port(&args.child_agent)?);
    let p = (args.parent_control.as_path(), &parent);
    let c = (args.child_control.as_path(), &child);

    let ports = [
        (child.hostname.as_str(), child_port),
        (parent.hostname.as_str(), parent_port),
    ];
    let streams = streams_to(args.grandchild_pid, &ports);
    if streams != child.hostname {
        return Err(format!(
            "the grandchild streams to {streams}, expected {}; restart it until it streams to the \
             child",
            child.hostname
        ));
    }

    let linked = wait_until(SETUP_WAIT, || pair_linked(p, c, &grandchild));
    detail.push(format!(
        "streams: {} holds {} connections to {}'s port, {} holds {} to {}'s; the grandchild \
         streams to {streams}",
        parent.hostname,
        connections(args.parent_pid, child_port),
        child.hostname,
        child.hostname,
        connections(args.child_pid, parent_port),
        parent.hostname
    ));
    let table_of =
        |dir: &Path, who: &Identity| format!("{}'s table: {}", who.hostname, names.table(dir));
    let mut tables = [
        table_of(&args.parent_control, &parent),
        table_of(&args.child_control, &child),
    ];
    detail.push(tables[0].clone());
    detail.push(tables[1].clone());
    detail.push(format!(
        "links: {}'s {}, {}'s {}",
        parent.hostname,
        names.links(&args.parent_control),
        child.hostname,
        names.links(&args.child_control)
    ));
    own_host_absent(&args.parent_control, &parent)?;
    own_host_absent(&args.child_control, &child)?;
    let (on_parent, on_child) = linked?;

    // a direct call each way arrives as from the parent: on the link the
    // callee dialled
    let seen = engine::echo_through(&args.parent_control, &child.machine_guid)?;
    expect_direct_from_parent(&seen, &parent).map_err(|e| {
        format!(
            "the call from {} to {}: {e}",
            parent.hostname, child.hostname
        )
    })?;
    let seen = engine::echo_through(&args.child_control, &parent.machine_guid)?;
    expect_direct_from_parent(&seen, &child).map_err(|e| {
        format!(
            "the call from {} to {}: {e}",
            child.hostname, parent.hostname
        )
    })?;
    detail.push(
        "a direct call each way arrived as from the handler's parent, not passed".to_string(),
    );

    // the parent reaches the grandchild through the child
    let route_down = || -> Result<Echoed, String> {
        let seen = engine::echo_through(&args.parent_control, &grandchild.machine_guid)?;
        let expected = (
            child.machine_guid.as_str(),
            child.hostname.as_str(),
            "parent",
            parent.machine_guid.as_str(),
            true,
        );
        expect_seen(&seen, expected)
            .map_err(|e| format!("the call from {} to the grandchild: {e}", parent.hostname))?;
        Ok(seen)
    };
    let seen = route_down()?;
    detail.push(format!(
        "{}'s call to the grandchild passed by {}, origin {} (request id {})",
        parent.hostname,
        names.of(&seen.machine_guid),
        names.of(&seen.origin),
        seen.request_id
    ));

    // the same two links on both engines for the hold; any change of a table
    // in that time is reported
    let hold = Duration::from_secs(args.hold);
    let started = Instant::now();
    while started.elapsed() < hold {
        std::thread::sleep(LOOK_EVERY);
        let now = (
            both(&args.parent_control, &parent, &child)?,
            both(&args.child_control, &child, &parent)?,
        );
        if now != (on_parent, on_child) {
            return Err(format!(
                "at {} of the hold the links changed: {}'s {:?} then {:?}, {}'s {:?} then {:?}",
                secs(started.elapsed()),
                parent.hostname,
                on_parent,
                now.0,
                child.hostname,
                on_child,
                now.1
            ));
        }
        own_host_absent(&args.parent_control, &parent)?;
        own_host_absent(&args.child_control, &child)?;

        let looked = [
            table_of(&args.parent_control, &parent),
            table_of(&args.child_control, &child),
        ];
        for (before, now) in tables.iter_mut().zip(looked) {
            if *before != now {
                detail.push(format!("at {} of the hold: {now}", secs(started.elapsed())));
                *before = now;
            }
        }
    }
    route_down()?;
    detail.push(format!(
        "both engines kept the same two links (one dialled, one accepted) for {}, and the call \
         to the grandchild still passed after it",
        secs(hold)
    ));
    Ok(())
}

// --------------------------------------------------------------------------------------------------------------------
// check 47

/// The `two-parents-failover` command.
pub(crate) fn two_parents_failover(args: &MoveArgs) -> std::process::ExitCode {
    let mut detail = Vec::new();
    let result = pair_failover(args, &mut detail);
    exit_code(report(47, "two-parents-failover", result, &detail))
}

fn pair_failover(args: &MoveArgs, detail: &mut Vec<String>) -> Result<(), String> {
    let within = Duration::from_secs(args.within);
    // the second destination is the parent, which streams to the child
    let parent = attached(&args.second_control)?;
    let child = attached(&args.child_control)?;
    let grandchild = attached(&args.grandchild_control)?;
    let names = Names(vec![&parent, &child, &grandchild]);
    let parent_port = port(&args.second_agent)?;
    let p = (args.second_control.as_path(), &parent);
    let c = (args.child_control.as_path(), &child);
    let ports = [
        (child.hostname.as_str(), port(&args.child_agent)?),
        (parent.hostname.as_str(), parent_port),
    ];

    let streams = streams_to(args.grandchild_pid, &ports);
    if streams != child.hostname {
        return Err(format!(
            "before the stop the grandchild streams to {streams}, expected {}; restart it until \
             it streams to the child",
            child.hostname
        ));
    }
    wait_until(SETUP_WAIT, || pair_linked(p, c, &grandchild))?;
    let seen = engine::echo_through(&args.second_control, &grandchild.machine_guid)?;
    let expected = (
        child.machine_guid.as_str(),
        child.hostname.as_str(),
        "parent",
        parent.machine_guid.as_str(),
        true,
    );
    expect_seen(&seen, expected).map_err(|e| format!("before the stop: {e}"))?;
    detail.push(format!(
        "before the stop: the grandchild streams to {streams}; {}'s call to it is passed by {}",
        parent.hostname, child.hostname
    ));

    let moved = Move {
        old_agent: &args.child_agent,
        old_port: port(&args.child_agent)?,
        parent_control: &args.second_control,
        parent: &parent,
        parent_port,
        node_control: &args.grandchild_control,
        node: &grandchild,
        node_pid: args.grandchild_pid,
    }
    .measure(within)?;
    detail.push(moved.describe("the grandchild", &child.hostname, &parent.hostname));

    let back = start_child(&args.child_agent, &args.child_control, within)?;

    // what the pair looks like while the child comes back, one line per
    // change, until the child's table has the grandchild through the parent
    let state = || {
        format!(
            "the grandchild streams to {}; {}'s table: {}; {}'s table: {}; {}'s links {}; {}'s \
             links {}",
            streams_to(args.grandchild_pid, &ports),
            parent.hostname,
            names.table(&args.second_control),
            child.hostname,
            names.table(&args.child_control),
            parent.hostname,
            names.links(&args.second_control),
            child.hostname,
            names.links(&args.child_control)
        )
    };
    let (gc, pg) = (&grandchild.machine_guid, &parent.machine_guid);
    let mut last = String::new();
    let tabled = wait_until(within, || {
        let now = state();
        if now != last {
            detail.push(format!(
                "at {} after the child's agent answered: {now}",
                secs(back.elapsed())
            ));
            last = now;
        }
        let hosts = engine::hosts(&args.child_control)?;
        expect_host(&hosts, gc, pg, 2).map_err(|e| format!("{}'s table: {e}", child.hostname))?;
        Ok(back.elapsed())
    })?;

    // the other direction of the pair: the child's engine reaches the
    // grandchild through the parent's
    let expected = (
        parent.machine_guid.as_str(),
        parent.hostname.as_str(),
        "parent",
        child.machine_guid.as_str(),
        true,
    );
    let seen = wait_until(within.saturating_sub(back.elapsed()), || {
        let seen = engine::echo_through(&args.child_control, gc)?;
        expect_seen(&seen, expected)?;
        Ok(seen)
    })
    .map_err(|e| format!("{}'s call to the grandchild: {e}", child.hostname))?;
    let called = back.elapsed();
    detail.push(format!(
        "{}'s table has the grandchild through {} at {} after the child's agent answered; {}'s \
         call to it is passed by {}, origin {}, at {} (request id {})",
        child.hostname,
        parent.hostname,
        secs(tabled),
        child.hostname,
        names.of(&seen.machine_guid),
        names.of(&seen.origin),
        secs(called),
        seen.request_id
    ));
    detail.push(format!("at the end: {}", state()));
    Ok(())
}
