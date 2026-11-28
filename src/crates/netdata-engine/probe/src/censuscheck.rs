//! Checks 48 to 53: the census (`netdata_engine_link::census`) and a call
//! repeated over an engine's restart, between engines (the `engine` command)
//! on real agents. Checks 48 to 52 (`census-check`) run on the chain of
//! check 38; check 53 (`census-two-parents`) under a parent and a child that
//! stream to each other, with the grandchild streaming to the child.
//!
//! The engines are started and stopped by the caller. Where a check needs an
//! engine stopped, started or restarted, it prints one line that says so and
//! waits; the script acts on these: `stop the child's engine now`,
//! `start the child's engine now`,
//! `restart the grandchild's engine with census version 1 only now`,
//! `restart the grandchild's engine with both census versions now`. A check
//! that stops or restarts an engine puts it back also when it fails.
//!
//! Every check prints one `PASS <number> <name>` or `FAIL <number> <name>: ...`
//! line, then its detail lines, also when it fails. Each compares the whole
//! list of entries of every census it asks for with the expected one, in
//! order; the expected GUIDs and host names are the engines' identities.

use std::collections::HashSet;
use std::path::Path;
use std::time::{Duration, Instant};

use netdata_engine_link::census::{v1, v2};

use crate::engine::{self, Census, Entry, Identity};
use crate::linkcheck::{TlsArgs, open_link, runtime, wait_until};
use crate::movecheck::{pair_linked, report};
use crate::routecheck::{
    Chain, ChainArgs, ENGINE_WAIT, START_CHILD_ENGINE, STOP_CHILD_ENGINE, attached, exit_code,
    expect_host, expect_seen, expect_served, holds, port, secs, streams_to, unreachable_text,
};

/// The time each census is given, in seconds.
const CENSUS_SECONDS: u64 = 5;
/// Check 52: the call that must fail while the child's engine is down, and
/// the call that waits for it, in seconds.
const SHORT_CALL_SECONDS: u64 = 1;
const LONG_CALL_SECONDS: u64 = 30;
/// Check 52: how long the long call waits before the engine is started.
const HEAD_START: Duration = Duration::from_secs(3);
/// Until the chain is linked again after an engine restarted.
const RELINK_WAIT: Duration = Duration::from_secs(30);
/// Check 53: until the engines are linked and the tables have the routes.
const SETUP_WAIT: Duration = Duration::from_secs(60);
/// Check 50: the calls on the link dialled by hand.
const CALL_DEADLINE: Duration = Duration::from_secs(5);

/// Lines the script acts on, beside those of check 40.
const RESTART_GRANDCHILD_V1: &str =
    "restart the grandchild's engine with census version 1 only now";
const RESTART_GRANDCHILD_BOTH: &str =
    "restart the grandchild's engine with both census versions now";

#[derive(clap::Args)]
pub(crate) struct CensusCheckArgs {
    #[command(flatten)]
    chain: ChainArgs,
    /// The child agent's web port, host:port, where a link is dialled by hand.
    #[arg(long)]
    child_agent: String,
    /// An enabled stream API key of the child agent.
    #[arg(long)]
    key_valid: String,
}

#[derive(clap::Args)]
pub(crate) struct CensusTwoParentsArgs {
    #[command(flatten)]
    chain: ChainArgs,
    /// The parent agent's web port, host:port.
    #[arg(long)]
    parent_agent: String,
    /// The child agent's web port, host:port.
    #[arg(long)]
    child_agent: String,
    /// The grandchild agent's process id, to see where it streams.
    #[arg(long)]
    grandchild_pid: u32,
}

// --------------------------------------------------------------------------------------------------------------------
// entries

/// The entry of a node that answered in `version`; only version 2 has the
/// host name.
fn answered(node: &Identity, version: u32) -> Entry {
    Entry {
        machine_guid: node.machine_guid.clone(),
        outcome: "answered".to_string(),
        reported_by: node.machine_guid.clone(),
        version,
        hostname: match version {
            2 => Some(node.hostname.clone()),
            _ => None,
        },
    }
}

/// The entry of a node that `reporter` could not reach.
fn unreachable(node: &Identity, reporter: &Identity) -> Entry {
    Entry {
        machine_guid: node.machine_guid.clone(),
        outcome: "unreachable".to_string(),
        reported_by: reporter.machine_guid.clone(),
        version: 0,
        hostname: None,
    }
}

/// A machine GUID by the host name of its engine's node.
fn name(nodes: &[&Identity], guid: &str) -> String {
    for node in nodes {
        if node.machine_guid == guid {
            return node.hostname.clone();
        }
    }
    guid.to_string()
}

fn describe(entries: &[Entry], nodes: &[&Identity]) -> String {
    let mut described = Vec::new();
    for entry in entries {
        described.push(format!(
            "{} {} by {} version {} host {}",
            name(nodes, &entry.machine_guid),
            entry.outcome,
            name(nodes, &entry.reported_by),
            entry.version,
            entry.hostname.as_deref().unwrap_or("-")
        ));
    }
    described.join("; ")
}

/// The asker's own entry first, no node twice, and exactly `expected`.
fn expect_entries(got: &[Entry], asker: &Identity, expected: &[Entry]) -> Result<(), String> {
    match got.first() {
        Some(first) if first.machine_guid == asker.machine_guid => {}
        _ => return Err("its own entry is not the first".to_string()),
    }

    let mut seen = HashSet::new();
    for entry in got {
        if !seen.insert(entry.machine_guid.as_str()) {
            return Err(format!("{} has more than one entry", entry.machine_guid));
        }
    }
    if got != expected {
        return Err(format!("the entries are {got:?}, expected {expected:?}"));
    }
    Ok(())
}

/// The census of the engine under `dir`, whose node is `asker`, described in
/// a detail line; its entries must be `expected`.
fn census_from(
    dir: &Path,
    asker: &Identity,
    nodes: &[&Identity],
    expected: &[Entry],
    detail: &mut Vec<String>,
) -> Result<Census, String> {
    let census = engine::census_reply(dir, CENSUS_SECONDS)?
        .map_err(|reason| format!("{}'s census: error {reason}", asker.hostname))?;
    detail.push(format!(
        "{}'s census in {} ms of {CENSUS_SECONDS} s: {}",
        asker.hostname,
        census.millis,
        describe(&census.entries, nodes)
    ));

    expect_entries(&census.entries, asker, expected)
        .map_err(|e| format!("{}'s census: {e}", asker.hostname))?;
    Ok(census)
}

// --------------------------------------------------------------------------------------------------------------------
// the chain

fn nodes<'c>(chain: &'c Chain) -> [&'c Identity; 3] {
    [&chain.parent, &chain.child, &chain.grandchild]
}

fn relinked(chain: &Chain) -> Result<(), String> {
    wait_until(RELINK_WAIT, || chain.linked())
}

/// The census from the parent's engine when every engine runs both
/// versions: the three nodes answered, each reported by itself, version 2,
/// with host names; the child's answer follows the parent's own entry, and
/// the child's answer starts with its own entry.
fn all_answer(chain: &Chain, detail: &mut Vec<String>) -> Result<Census, String> {
    let expected = [
        answered(&chain.parent, 2),
        answered(&chain.child, 2),
        answered(&chain.grandchild, 2),
    ];
    census_from(
        &chain.args.parent_control,
        &chain.parent,
        &nodes(chain),
        &expected,
        detail,
    )
}

/// Asks for the child's engine to stop and waits until it no longer answers
/// and the parent's engine no longer holds its link.
fn stop_child_engine(chain: &Chain) -> Result<(), String> {
    let args = chain.args;
    println!("{STOP_CHILD_ENGINE}");

    wait_until(ENGINE_WAIT, || {
        match engine::identity(&args.child_control) {
            Err(_) => Ok(()),
            Ok(_) => Err("the child's engine still answers".to_string()),
        }
    })?;
    wait_until(ENGINE_WAIT, || {
        let links = engine::links(&args.parent_control)?;
        match holds(&links, &chain.child.machine_guid, "accepted") {
            Err(_) => Ok(()),
            Ok(_) => Err("the parent's engine still holds the child's link".to_string()),
        }
    })
}

/// Asks for the child's engine to start and waits until it attached; how
/// long that took from the prompt.
fn start_child_engine(chain: &Chain) -> Result<Duration, String> {
    println!("{START_CHILD_ENGINE}");
    let prompted = Instant::now();
    attached(&chain.args.child_control)?;
    Ok(prompted.elapsed())
}

/// The `since` of the grandchild's link at the child's engine.
fn grandchild_link(chain: &Chain) -> Result<u128, String> {
    let links = engine::links(&chain.args.child_control)?;
    holds(&links, &chain.grandchild.machine_guid, "accepted")
        .map_err(|e| format!("the child's engine: {e}"))
}

/// Asks for the grandchild's engine to be restarted as `line` says, and
/// waits until the child's engine holds a new link from it and the chain is
/// linked; how long that took from the prompt.
fn restart_grandchild(chain: &Chain, line: &str) -> Result<Duration, String> {
    let before = grandchild_link(chain).ok();
    println!("{line}");
    let prompted = Instant::now();

    wait_until(RELINK_WAIT, || {
        if grandchild_link(chain).ok() == before {
            return Err("the child's engine holds the grandchild's link of before".to_string());
        }
        chain.linked()
    })?;
    Ok(prompted.elapsed())
}

// --------------------------------------------------------------------------------------------------------------------
// checks 48 to 52

/// The `census-check` command.
pub(crate) fn census_check(args: &CensusCheckArgs) -> std::process::ExitCode {
    let runtime = runtime();
    let chain = Chain::new(&args.chain);
    let get = || chain.as_ref().map_err(Clone::clone);

    let mut passed = true;
    passed &= run(48, "census-all", |detail| {
        get().and_then(|chain| census_all(chain, detail))
    });
    passed &= run(49, "census-partial", |detail| {
        get().and_then(|chain| census_partial(chain, detail))
    });
    passed &= run(50, "census-refused", |detail| {
        get().and_then(|chain| runtime.block_on(census_refused(chain, args, detail)))
    });
    passed &= run(51, "census-versions", |detail| {
        get().and_then(|chain| census_versions(chain, detail))
    });
    passed &= run(52, "repeat-over-restart", |detail| {
        get().and_then(|chain| repeat_over_restart(chain, detail))
    });
    exit_code(passed)
}

fn run(
    number: u32,
    name: &str,
    check: impl FnOnce(&mut Vec<String>) -> Result<(), String>,
) -> bool {
    let mut detail = Vec::new();
    let result = check(&mut detail);
    report(number, name, result, &detail)
}

/// 48.
fn census_all(chain: &Chain, detail: &mut Vec<String>) -> Result<(), String> {
    relinked(chain)?;
    all_answer(chain, detail).map(drop)
}

/// 49.
fn census_partial(chain: &Chain, detail: &mut Vec<String>) -> Result<(), String> {
    relinked(chain)?;
    let args = chain.args;
    let (child, grandchild) = (&chain.child.machine_guid, &chain.grandchild.machine_guid);

    let stopped = stop_child_engine(chain).and_then(|()| {
        // the agents run on, so the parent's table still lists both
        let hosts = engine::hosts(&args.parent_control)?;
        expect_host(&hosts, child, child, 1)
            .and_then(|()| expect_host(&hosts, grandchild, child, 2))
            .map_err(|e| format!("with the child's engine stopped, the parent's table: {e}"))?;

        let expected = [
            answered(&chain.parent, 2),
            unreachable(&chain.child, &chain.parent),
            unreachable(&chain.grandchild, &chain.parent),
        ];
        let census = census_from(
            &args.parent_control,
            &chain.parent,
            &nodes(chain),
            &expected,
            detail,
        )?;

        // most of the time: a child with no link uses the time given to the
        // children, four fifths, less the last pause between attempts
        let given = CENSUS_SECONDS * 1000;
        if census.millis * 2 <= given || census.millis >= given {
            return Err(format!(
                "the census took {} ms, expected more than half of {given} ms and less than all",
                census.millis
            ));
        }
        Ok(())
    });

    let started = start_child_engine(chain).and_then(|took| {
        relinked(chain)?;
        Ok(took)
    });
    stopped?;
    let took = started?;
    detail.push(format!(
        "the child's engine attached {} after the prompt to start it",
        secs(took)
    ));

    all_answer(chain, detail).map(drop)
}

/// 50.
async fn census_refused(
    chain: &Chain<'_>,
    args: &CensusCheckArgs,
    detail: &mut Vec<String>,
) -> Result<(), String> {
    relinked(chain)?;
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

    let result = async {
        expect_census_refused(&link).await?;
        // the control: the same link serves a service open to any caller
        expect_served(&link, &me).await
    }
    .await;
    link.close();
    result?;
    detail.push(
        "on a link dialled by hand to the child's agent, as a child of its engine: the census, \
         versions 2 and 1, refused; the lab's echo on the same link served"
            .to_string(),
    );

    // the control from above: the child's handler answers the parent's call
    all_answer(chain, detail).map(drop)
}

/// Both versions of the census on `link`, the child's engine as the far
/// side, are refused.
async fn expect_census_refused(link: &netdata_engine_link::Link) -> Result<(), String> {
    let mut request = tonic::Request::new(v2::CountRequest { asked: Vec::new() });
    request.set_timeout(CALL_DEADLINE);
    let newest = v2::census_client::CensusClient::new(link.channel())
        .count(request)
        .await
        .map(|reply| reply.into_inner().nodes.len());

    let mut request = tonic::Request::new(v1::CountRequest { asked: Vec::new() });
    request.set_timeout(CALL_DEADLINE);
    let oldest = v1::census_client::CensusClient::new(link.channel())
        .count(request)
        .await
        .map(|reply| reply.into_inner().nodes.len());

    for (version, outcome) in [(2, newest), (1, oldest)] {
        match outcome.map_err(netdata_engine_link::CallError::from) {
            Err(netdata_engine_link::CallError::Refused(_)) => {}
            Err(e) => {
                return Err(format!(
                    "the census version {version}: {e}, expected refused"
                ));
            }
            Ok(count) => {
                return Err(format!(
                    "the census version {version} answered with {count} entries, expected refused"
                ));
            }
        }
    }
    Ok(())
}

/// 51.
fn census_versions(chain: &Chain, detail: &mut Vec<String>) -> Result<(), String> {
    relinked(chain)?;

    let oldest = restart_grandchild(chain, RESTART_GRANDCHILD_V1).and_then(|took| {
        detail.push(format!(
            "the grandchild's engine with version 1 only linked {} after the prompt",
            secs(took)
        ));
        // the child calls version 2, then version 1 on the same channel
        let expected = [
            answered(&chain.parent, 2),
            answered(&chain.child, 2),
            answered(&chain.grandchild, 1),
        ];
        census_from(
            &chain.args.parent_control,
            &chain.parent,
            &nodes(chain),
            &expected,
            detail,
        )
    });

    let both = restart_grandchild(chain, RESTART_GRANDCHILD_BOTH);
    oldest?;
    let took = both?;
    detail.push(format!(
        "the grandchild's engine with both versions linked {} after the prompt",
        secs(took)
    ));

    all_answer(chain, detail).map(drop)
}

/// 52.
fn repeat_over_restart(chain: &Chain, detail: &mut Vec<String>) -> Result<(), String> {
    relinked(chain)?;
    let dir = chain.args.parent_control.clone();
    let child = chain.child.machine_guid.clone();

    let waiting = stop_child_engine(chain).and_then(|()| {
        // the control: the engine is really down
        let short = engine::call_reply(&dir, &child, SHORT_CALL_SECONDS)?;
        match &short.outcome {
            Err(reason) if *reason == unreachable_text() => {}
            Err(reason) => {
                return Err(format!(
                    "the call of {SHORT_CALL_SECONDS} s with the child's engine stopped: \
                     {reason}, expected unreachable"
                ));
            }
            Ok(seen) => {
                return Err(format!(
                    "the call of {SHORT_CALL_SECONDS} s with the child's engine stopped was \
                     served ({seen:?}), expected unreachable"
                ));
            }
        }
        detail.push(format!(
            "with the child's engine stopped, the call of {SHORT_CALL_SECONDS} s: unreachable \
             after {} ms",
            short.millis
        ));

        let started = Instant::now();
        let (dir, child) = (dir.clone(), child.clone());
        let long = std::thread::spawn(move || {
            let reply = engine::call_reply(&dir, &child, LONG_CALL_SECONDS);
            (reply, Instant::now())
        });
        std::thread::sleep(HEAD_START);
        Ok((started, long))
    });

    // started in every case once it was stopped, while the long call waits
    let prompted = Instant::now();
    let attached = start_child_engine(chain);
    let (started, long) = waiting?;
    let (reply, ended) = long
        .join()
        .map_err(|_| "the thread of the long call panicked".to_string())?;
    let attached = attached?;

    let called = reply?;
    let seen = called
        .outcome
        .map_err(|reason| format!("the call of {LONG_CALL_SECONDS} s: {reason}, expected ok"))?;
    let parent = chain.parent.machine_guid.as_str();
    expect_seen(
        &seen,
        (
            parent,
            chain.parent.hostname.as_str(),
            "parent",
            parent,
            false,
        ),
    )
    .map_err(|e| format!("the call of {LONG_CALL_SECONDS} s: {e}"))?;

    if ended <= prompted {
        return Err(format!(
            "the call of {LONG_CALL_SECONDS} s answered before the engine was started"
        ));
    }
    // well within: before half its time
    if called.millis * 2 >= LONG_CALL_SECONDS * 1000 {
        return Err(format!(
            "the call of {LONG_CALL_SECONDS} s answered after {} ms, expected within half its time",
            called.millis
        ));
    }
    detail.push(format!(
        "the call of {LONG_CALL_SECONDS} s started {} before the prompt to start the child's \
         engine; the engine attached {} after the prompt; the call answered ok {} after the \
         prompt, {} ms after it started (request id {})",
        secs(prompted.saturating_duration_since(started)),
        secs(attached),
        secs(ended.saturating_duration_since(prompted)),
        called.millis,
        seen.request_id
    ));

    relinked(chain)
}

// --------------------------------------------------------------------------------------------------------------------
// check 53

/// The `census-two-parents` command.
pub(crate) fn census_two_parents(args: &CensusTwoParentsArgs) -> std::process::ExitCode {
    let mut detail = Vec::new();
    let result = two_parents(args, &mut detail);
    exit_code(report(53, "census-two-parents", result, &detail))
}

fn two_parents(args: &CensusTwoParentsArgs, detail: &mut Vec<String>) -> Result<(), String> {
    let dirs = &args.chain;
    let parent = attached(&dirs.parent_control)?;
    let child = attached(&dirs.child_control)?;
    let grandchild = attached(&dirs.grandchild_control)?;
    let nodes = [&parent, &child, &grandchild];
    let gc = &grandchild.machine_guid;

    let ports = [
        (child.hostname.as_str(), port(&args.child_agent)?),
        (parent.hostname.as_str(), port(&args.parent_agent)?),
    ];
    let streams = streams_to(args.grandchild_pid, &ports);
    if streams != child.hostname {
        return Err(format!(
            "the grandchild streams to {streams}, expected {}; restart it until it streams to the \
             child",
            child.hostname
        ));
    }
    let p = (dirs.parent_control.as_path(), &parent);
    let c = (dirs.child_control.as_path(), &child);
    wait_until(SETUP_WAIT, || {
        pair_linked(p, c, &grandchild)?;
        let hosts = engine::hosts(&dirs.child_control)?;
        expect_host(&hosts, gc, gc, 1).map_err(|e| format!("{}'s table: {e}", child.hostname))?;
        let links = engine::links(&dirs.grandchild_control)?;
        holds(&links, &child.machine_guid, "dialled")
            .map_err(|e| format!("the grandchild's engine: {e}"))?;
        Ok(())
    })?;
    detail.push(format!("the grandchild streams to {streams}"));

    // the parent asks the child, which asks the grandchild and leaves the
    // parent, which asked
    let expected = [
        answered(&parent, 2),
        answered(&child, 2),
        answered(&grandchild, 2),
    ];
    census_from(&dirs.parent_control, &parent, &nodes, &expected, detail)?;

    // the child asks its direct children, the parent and the grandchild, in
    // the order of its table, by machine GUID; the parent leaves the
    // grandchild, which is behind the child
    let mut children = vec![answered(&parent, 2), answered(&grandchild, 2)];
    children.sort_by(|a, b| a.machine_guid.cmp(&b.machine_guid));
    let mut expected = vec![answered(&child, 2)];
    expected.extend(children);
    census_from(&dirs.child_control, &child, &nodes, &expected, detail)?;
    Ok(())
}
