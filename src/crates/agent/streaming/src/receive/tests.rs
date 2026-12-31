// SPDX-License-Identifier: GPL-3.0-or-later
//! Children over real sockets: the one of this crate, and one that sends what a test writes.

mod hostile;
mod parent;

use std::{
    io::Read,
    sync::{Arc, atomic::Ordering},
    time::{Duration, Instant},
};

use nd_base::Seconds;
use nd_model::{Chart, ChartFlags, Labels};
use nd_stream_proto::{Capabilities, conf::StreamConf, handshake::HandshakeReason as Reason};
use uuid::Uuid;

use super::{
    News,
    live::{Live, Received},
    settings::Times,
};
use crate::send::tests::child::{self, Child, chart, collect, conf, eventually, stored, wall};
use parent::{Event, KEY, Options, Parent, RawChild, query};

const RAW: &str = "44444444-4444-4444-4444-444444444444";

/// Everything the child has is at the parent, and nothing else. The first sample ever is not: a parent asks for what
/// is after the start of the retention.
fn assert_same(parent: &Parent, child: &Child, charts: &[Arc<Chart>]) {
    let guid = &*child.local.machine_guid_text;
    let has_all = || {
        charts.iter().all(|chart| {
            let theirs = parent
                .host(guid)
                .and_then(|host| host.chart_by_id(&chart.id));
            theirs.is_some_and(|theirs| {
                theirs.last_updated() == chart.last_updated() && !theirs.is_replicating()
            })
        })
    };
    eventually("the parent has the last samples", has_all);
    let host = parent.host(guid).unwrap();
    for chart in charts {
        let theirs = stored(&host.chart_by_id(&chart.id).unwrap());
        for (dimension, mut samples) in stored(chart) {
            let theirs = &theirs[&dimension];
            if theirs.len() + 1 == samples.len() {
                samples.pop_first();
            }
            let missing: Vec<_> = samples
                .iter()
                .filter(|s| theirs.get(s.0) != Some(s.1))
                .collect();
            assert!(
                missing.is_empty() && theirs.len() == samples.len(),
                "{} {dimension}: {} of {} missing, first {:?}, parent has {}",
                &*chart.id,
                missing.len(),
                samples.len(),
                missing.first(),
                theirs.len(),
            );
        }
    }
}

/// So far back that a test can go on with a second in each millisecond, and does not reach the future.
const ROOM: Seconds = 20_000;

fn fill(chart: &Arc<Chart>, seconds: Seconds) {
    let end = wall() - ROOM;
    for at in end - seconds..end {
        assert!(collect(chart, at));
    }
}

fn is_live(parent: &Parent, child: &Child) -> bool {
    let host = parent.host(&child.local.machine_guid_text);
    host.is_some_and(|host| {
        let status = parent.receivers.status(&host);
        let connection = status.and_then(|status| status.connection);
        connection.is_some_and(|c| c.replicating.now == 0 && c.replication_answers > 0)
    })
}

fn run(charts: &[Arc<Chart>], mut until: impl FnMut() -> bool) {
    let mut now = charts
        .iter()
        .map(|chart| chart.last_updated())
        .max()
        .unwrap();
    eventually("the end of collection", || {
        now += 1;
        assert!(now < wall(), "the parent refuses samples from the future");
        for chart in charts {
            collect(chart, now);
        }
        std::thread::sleep(Duration::from_millis(1));
        until()
    });
}

fn with_compression(name: Option<&str>) -> Options {
    match name {
        Some(name) => Options::default().with("compression algorithms order", name),
        None => Options::default().with("enable compression", "no"),
    }
}

#[test]
fn history_then_live_with_every_compression() {
    let all = [
        (Some("zstd"), Capabilities::ZSTD),
        (Some("lz4"), Capabilities::LZ4),
        (Some("gzip"), Capabilities::GZIP),
        (Some("brotli"), Capabilities::BROTLI),
        (None, Capabilities::empty()),
    ];
    let any = all
        .iter()
        .fold(Capabilities::empty(), |any, one| any | one.1);
    for (name, capability) in all {
        let parent = Parent::new(with_compression(name));
        let child = Child::new(conf(&parent.address.to_string()));
        let charts = [chart(&child.local, "a", 3), chart(&child.local, "b", 1)];
        for chart in &charts {
            fill(chart, 9000);
        }
        run(&charts, || is_live(&parent, &child));
        let mut more = 300;
        run(&charts, || {
            more -= 1;
            more == 0
        });
        assert_same(&parent, &child, &charts);
        let host = parent.host(child::LOCAL).unwrap();
        assert_eq!(&*host.info().hostname, "child");
        let status = parent.receivers.status(&host).unwrap();
        assert!(status.bytes_in > 1000 && status.bytes_out > 100);
        let connection = status.connection.unwrap();
        assert_eq!(connection.capabilities & any, capability);
        assert_eq!(connection.ends.unwrap().local, parent.address);
        assert!(!connection.tls);
        assert_eq!(parent.receivers.connected(), 1);
        let us = parent.hosts.localhost().unwrap();
        assert_eq!(us.labels().get("_is_parent").map(|v| &**v), Some("true"));
        // the higher tier has the same samples
        let theirs = host.chart_by_id(&charts[0].id).unwrap();
        assert!(theirs.dimensions()[0].metrics[1].retention().is_some());
        child.sender.stop(&child.local, Reason::SHUTDOWN);
        eventually("the child is gone", || parent.receivers.connected() == 0);
        assert_eq!(parent.endings(), [Reason::CLOSED_BY_REMOTE]);
        assert!(theirs.flags().contains(ChartFlags::OBSOLETE) || !host.is_online());
        assert_eq!(us.labels().get("_is_parent").map(|v| &**v), Some("false"));
    }
}

#[test]
fn nothing_is_lost_when_connections_break() {
    let parent = Parent::new(Options::default());
    let child = Child::new(conf(&parent.address.to_string()));
    let charts = [chart(&child.local, "a", 2), chart(&child.local, "b", 2)];
    for chart in &charts {
        fill(chart, 20_000);
    }
    for round in 0..15 {
        run(&charts, || is_live(&parent, &child));
        let host = parent.host(child::LOCAL).unwrap();
        let limit = Duration::from_secs(20);
        assert!(
            parent
                .receivers
                .disconnect(&host, Reason::SIGNALED_TO_STOP, limit)
        );
        // the child may be back already, as it does not wait after a connection that lasted
        // a gap in the live stream, long or short
        let mut more = round * 10;
        run(&charts, || {
            more -= 1;
            more <= 0
        });
    }
    run(&charts, || is_live(&parent, &child));
    assert_same(&parent, &child, &charts);
    let host = parent.host(child::LOCAL).unwrap();
    let bytes = parent.receivers.status(&host).unwrap().bytes_in;
    assert!(bytes > 10_000);
}

#[test]
fn without_replication_there_is_only_what_comes_live() {
    let parent = Parent::new(Options::default().with("enable replication", "no"));
    let child = Child::new(conf(&parent.address.to_string()));
    let chart = chart(&child.local, "a", 1);
    fill(&chart, 5000);
    let charts = [chart];
    let has_some = || {
        let host = parent.host(child::LOCAL)?;
        let theirs = host.chart_by_id(&charts[0].id)?;
        let has = theirs.dimensions().first()?.metrics.first()?.retention()?;
        (has.last > has.first + 10).then_some(has.first)
    };
    run(&charts, || has_some().is_some());
    assert!(has_some().unwrap() >= wall() - ROOM);
}

#[test]
fn refusals_say_why() {
    let of_key = |name: &'static str, value: &str| Options::default().with(name, value);
    let refusal = |options: Options, query: &str| {
        let parent = Parent::new(options);
        let child = RawChild::new(&parent, query);
        assert_eq!(parent.receivers.connected(), 0);
        child.reply
    };
    let denied = "You are not permitted to access this. Check the logs for more info.";
    let busy = "The server is too busy now to accept this request. Try later.";
    let ask = query(RAW);
    assert_eq!(refusal(of_key("enabled", "no"), &ask), denied);
    assert_eq!(refusal(of_key("allow from", "10.*"), &ask), denied);
    assert_eq!(refusal(of_key("allow from", "!localhost *"), &ask), denied);
    assert_eq!(refusal(Options::default(), &ask.replace(KEY, RAW)), denied);
    assert_eq!(refusal(Options::default(), &ask.replace(RAW, "x")), denied);
    assert_eq!(
        refusal(Options::default(), &ask.replace("hostname", "h")),
        denied
    );
    let mut of_machine = Options::default();
    of_machine.conf.push((RAW, "enabled", "no".into()));
    assert_eq!(refusal(of_machine, &ask), denied);
    assert_eq!(
        refusal(Options::default(), &query(parent::GUID)),
        "Don't hit me baby, you are trying to stream my localhost back"
    );

    let parent = Parent::new(of_key("allow from", "localhost"));
    let node = parent
        .hosts
        .define_virtual_node(RAW, "node", &Labels::default(), wall());
    node.unwrap();
    assert_eq!(
        RawChild::new(&parent, &ask).reply,
        "Don't hit me baby, you are trying to stream my vnode back"
    );
    let first = RawChild::accepted(&parent, "55555555-5555-5555-5555-555555555555");
    assert_eq!(
        RawChild::new(&parent, &query("55555555-5555-5555-5555-555555555555")).reply,
        "This GUID is already streaming to this server"
    );
    assert_eq!(parent.receivers.connected(), 1);
    drop(first);
    let (requests, endings) = parent.receivers.endings();
    assert_eq!(requests, 3);
    assert!(endings.contains(&(Reason::VNODE_IS_LOCAL, 1)));
    parent.receivers.shutdown();
    assert_eq!(RawChild::new(&parent, &ask).reply, busy);
}

#[test]
fn children_are_accepted_at_a_pace() {
    let parent = Parent::new(Options {
        accept_every: 1000,
        ..Options::default()
    });
    let _first = RawChild::accepted(&parent, RAW);
    let second = RawChild::new(&parent, &query("55555555-5555-5555-5555-555555555555"));
    assert!(second.reply.contains("too busy"));
}

#[test]
fn a_stale_connection_makes_room() {
    let parent = Parent::new(Options {
        times: Times {
            stale: Duration::from_millis(200),
            ..Options::default().times
        },
        ..Options::default()
    });
    let mut old = RawChild::accepted(&parent, RAW);
    assert!(!RawChild::new(&parent, &query(RAW)).is_accepted());
    std::thread::sleep(Duration::from_millis(300));
    // another machine with a copy of its identity does not throw it out
    let other = RawChild::new(&parent, &query(RAW).replace("=raw", "=other"));
    assert!(other.reply.contains("not permitted"));
    assert!(parent.endings().is_empty());
    let new = RawChild::accepted(&parent, RAW);
    assert_eq!(parent.endings(), [Reason::STALE_RECEIVER]);
    assert_eq!(old.socket.read(&mut [0]).unwrap(), 0);
    assert_eq!(parent.receivers.connected(), 1);
    assert_eq!(
        parent
            .host(RAW)
            .unwrap()
            .connections
            .load(std::sync::atomic::Ordering::Relaxed),
        2
    );
    drop(new);
}

#[test]
fn a_silent_child_is_disconnected() {
    let parent = Parent::new(Options {
        times: Times {
            idle: Duration::from_millis(200),
            ..Options::default().times
        },
        ..Options::default()
    });
    let mut child = RawChild::new(&parent, &query(RAW));
    // two of its intervals are longer than the limit
    let start = Instant::now();
    child.send("BEGIN");
    eventually("it is gone", || !parent.endings().is_empty());
    assert_eq!(parent.endings(), [Reason::TIMEOUT]);
    assert!(start.elapsed() > Duration::from_millis(1900));
}

const CHART: &str = "CHART 'app.x' '' 'Title' 'units' 'fam' 'ctx' line 10 1 '' 'plug' 'mod'\nDIMENSION 'd' '' absolute 1 1\n";

#[test]
fn refused_samples_are_counted_over_connections() {
    let parent = Parent::new(Options::default());
    // a point without a time
    let bad = "BEGIN2 app.x 1 0 #\nSET2 d 1 # A\nEND2\n";
    let refused = || {
        let host = parent.host(RAW)?;
        Some(parent.receivers.status(&host)?.refused)
    };
    let count = || refused().map_or(0, |refused| refused.invalid_time);
    for connection in 1..=2 {
        let mut child = RawChild::accepted(&parent, RAW);
        child.send(CHART);
        child.send(bad);
        eventually("it is counted while the child is there", || {
            count() == connection
        });
        drop(child);
        eventually("the child is gone", || parent.receivers.connected() == 0);
        assert_eq!(count(), connection);
    }
    assert_eq!(refused().map(|refused| refused.total()), Some(2));
}

#[test]
fn history_that_does_not_come_ends_the_connection() {
    let parent = Parent::new(Options {
        times: Times {
            replication: Duration::from_millis(300),
            ..Options::default().times
        },
        ..Options::default()
    });
    let mut child = RawChild::accepted(&parent, RAW);
    let now = wall();
    child.send(&format!(
        "{CHART}CHART_DEFINITION_END {} {now} {now}\n",
        now - 500
    ));
    child.expect("REPLAY_CHART \"app.x\" ");
    let host = parent.host(RAW).unwrap();
    let receiving = parent.receivers.receiving(&host);
    assert_eq!((receiving.now, receiving.started), (1, 1));
    eventually("it is gone", || !parent.endings().is_empty());
    assert_eq!(parent.endings(), [Reason::REPLICATION_STALLED]);
    assert!(!host.chart_by_id("app.x").unwrap().is_replicating());
}

/// Only complete seconds count: what was cut in the middle is asked for again.
#[test]
fn a_connection_that_ends_inside_a_second_loses_nothing() {
    let parent = Parent::new(Options::default());
    let now = wall() / 10 * 10;
    let mut child = RawChild::accepted(&parent, RAW);
    let end = |child: &mut RawChild| {
        child.send(&format!(
            "{CHART}CHART_DEFINITION_END {} {now} {now}\n",
            now - 100
        ));
        child.expect("REPLAY_CHART \"app.x\" ")
    };
    end(&mut child);
    child.send(&format!(
        "RBEGIN 'app.x' {} {} {now}\nRSET 'd' 5 ''\nRBEGIN 'app.x' {} {} {now}\nRSET 'd' 6",
        now - 51,
        now - 50,
        now - 50,
        now - 49
    ));
    let stored = || {
        let chart = parent.host(RAW)?.chart_by_id("app.x")?;
        let has = chart.dimensions().first()?.metrics[0].retention()?;
        Some(has.last)
    };
    eventually("the row is there", || stored().is_some());
    drop(child);
    eventually("it is gone", || !parent.endings().is_empty());
    let mut child = RawChild::accepted(&parent, RAW);
    let asked = end(&mut child);
    let last = stored().unwrap();
    assert!(asked.contains(&format!(" {last} ")), "{asked} after {last}");
    assert!(last < now - 48);
}

#[test]
fn a_parser_error_ends_the_connection() {
    let parent = Parent::new(Options::default());
    let mut child = RawChild::accepted(&parent, RAW);
    child.send("SET 'nothing' = 1\nBEGIN 'no.such.chart'\n");
    eventually("it is gone", || !parent.endings().is_empty());
    assert_eq!(parent.endings(), [Reason::PARSER_FAILED]);
}

#[test]
fn a_child_whose_connection_a_bug_ended_comes_back() {
    let parent = Parent::new(Options::default());
    parent.world.panics.store(true, Ordering::Relaxed);
    let claim = |child: &mut RawChild, id| {
        child.send(&format!("CLAIMED_ID '{RAW}' '{}'\n", Uuid::from_u128(id)));
    };
    let mut child = RawChild::accepted(&parent, RAW);
    claim(&mut child, 5);
    eventually("it is gone", || !parent.endings().is_empty());
    assert_eq!(parent.endings(), [Reason::INTERNAL_ERROR]);
    assert_eq!(parent.receivers.connected(), 0);

    let mut child = RawChild::accepted(&parent, RAW);
    claim(&mut child, 6);
    let heard = Event::Claimed(Some(Uuid::from_u128(6)));
    eventually("it is heard again", || {
        parent.world.events.lock().contains(&heard)
    });
    assert_eq!(parent.receivers.connected(), 1);
}

#[test]
fn a_virtual_node_takes_the_place_of_a_child() {
    let parent = Parent::new(Options::default());
    let mut child = RawChild::accepted(&parent, RAW);
    child.send(CHART);
    eventually("the chart", || {
        parent.host(RAW).unwrap().chart_by_id("app.x").is_some()
    });
    let node = parent
        .hosts
        .define_virtual_node(RAW, "node", &Labels::default(), wall());
    assert!(node.unwrap().is_virtual());
    assert_eq!(parent.endings(), [Reason::LOCAL_VNODE_CLAIMED]);
    assert_eq!(child.socket.read(&mut [0]).unwrap(), 0);
}

/// The child has the host already, but its connection cannot be seen yet.
#[test]
fn a_virtual_node_waits_for_a_child_that_attaches() {
    let parent = Parent::new(Options::default());
    let pin = parent
        .hosts
        .define_host(&child::host_spec(RAW, "raw"), wall())
        .unwrap();
    let received = Received::of_or_new(&pin);
    let turn = received.turn.lock();
    let attachment = pin.attach(wall()).unwrap();
    let live = Arc::new(Live::new(
        attachment,
        Capabilities::default(),
        wall(),
        String::new(),
        false,
    ));
    std::thread::scope(|scope| {
        let claim = scope.spawn(|| {
            let limit = Duration::from_secs(20);
            parent
                .receivers
                .disconnect(&pin, Reason::LOCAL_VNODE_CLAIMED, limit)
        });
        std::thread::sleep(Duration::from_millis(50));
        *received.current.lock() = Some(live.clone());
        drop(turn);
        eventually("it is told to end", || live.stop.is_cancelled());
        assert_eq!(live.reason(), Reason::LOCAL_VNODE_CLAIMED);
        *received.current.lock() = None;
        pin.detach(attachment, wall());
        live.set_gone();
        assert!(claim.join().unwrap());
    });
}

#[test]
fn the_reason_is_of_now() {
    let parent = Parent::new(Options::default());
    let status = || {
        let status = parent.receivers.status(&parent.host(RAW).unwrap()).unwrap();
        (Reason::shown(status.reason), status.connection.is_some())
    };
    for _ in 0..2 {
        let ended = parent.endings().len();
        let child = RawChild::accepted(&parent, RAW);
        assert_eq!(status(), ("CONNECTED", true));
        drop(child);
        eventually("it is gone", || parent.endings().len() > ended);
        assert_eq!(status(), (Reason::CLOSED_BY_REMOTE.name(), false));
    }
}

#[test]
fn health_follows_the_configuration() {
    let of = |options: Options| {
        let parent = Parent::new(options);
        let child = RawChild::accepted(&parent, RAW);
        drop(child);
        eventually("it is gone", || !parent.endings().is_empty());
        let events = parent.events();
        let [Event::Connected(id, health), Event::Disconnected(_, end)] = &events[..] else {
            panic!("{events:?}");
        };
        assert_eq!(id, RAW);
        (*health, end.stop_health)
    };
    let (health, stop) = of(Options::default().with("health enabled by default", "auto"));
    assert!(health.enabled && health.postponed_until > wall() && stop);
    let (health, stop) = of(Options::default().with("health enabled by default", "yes"));
    assert!(health.enabled && stop);
    let (health, stop) = of(Options::default().with("health enabled by default", "no"));
    assert_eq!(
        (health.enabled, health.postponed_until, stop),
        (false, 0, false)
    );
}

#[test]
fn identities_go_both_ways() {
    let parent = Parent::new(Options::default());
    *parent.world.claim_id.lock() = Some(Uuid::from_u128(5));
    let mut child = RawChild::accepted(&parent, RAW);
    child.send(&format!("CLAIMED_ID {RAW} {}\n", Uuid::from_u128(9)));
    let claimed = Event::Claimed(Some(Uuid::from_u128(9)));
    eventually("the claim", || parent.events().contains(&claimed));
    let host = parent.host(RAW).unwrap();
    host.node_id.store(Some(Arc::new(Uuid::from_u128(7))));
    parent.receivers.tell_child(&host, News::NodeId);
    let got = child.expect("cloud.invalid");
    let node_id = format!(
        "NODE_ID '{}' '{}' 'https://cloud.invalid'\n",
        Uuid::from_u128(5),
        Uuid::from_u128(7)
    );
    assert!(got.contains(&node_id), "{got}");

    // Cloud does not know the parent any more
    *parent.world.claim_id.lock() = None;
    host.node_id.store(None);
    parent.receivers.tell_child(&host, News::NodeId);
    let nil = Uuid::nil();
    child.expect(&format!(
        "NODE_ID '{nil}' '{nil}' 'https://cloud.invalid'\n"
    ));

    child.send("JSON STREAM_PATH\n{\"version\":1,\"streaming_path\":[]}\nJSON_PAYLOAD_END\n");
    parent.receivers.tell_child(&host, News::Path);
    let path = child.expect("JSON_PAYLOAD_END");
    assert!(
        path.contains("STREAM_PATH") && path.contains(parent::GUID),
        "{path}"
    );
    child.send("JSON ML_MODEL\n{\"a\":1}\nJSON_PAYLOAD_END\n");
    eventually("the model", || {
        parent
            .events()
            .iter()
            .any(|event| matches!(event, Event::Model(json) if json.trim() == "{\"a\":1}"))
    });
}

#[test]
fn functions_of_a_child() {
    use nd_functions::{Access, Request};
    let parent = Parent::new(Options::default());
    let mut child = RawChild::accepted(&parent, RAW);
    child.send("FUNCTION GLOBAL \"echo\" 10 \"help\" \"top\" \"0xFFFF\" 100 1\n");
    let host = parent.host(RAW).unwrap();
    let functions = parent.world.functions(&host);
    eventually("the function", || functions.available("echo"));
    let transaction = Uuid::from_u128(42);
    let world = parent.world.clone();
    let start = |transaction: Uuid| {
        let (world, functions) = (world.clone(), functions.clone());
        std::thread::spawn(move || {
            let runtime = tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
                .unwrap();
            runtime.block_on(world.service().call(
                &functions,
                Request {
                    command: b"echo a b",
                    access: Access(u32::MAX),
                    transaction: Some(transaction),
                    timeout_s: 60,
                    ..Request::default()
                },
                &(),
            ))
        })
    };
    let call = start(transaction);
    let text = child.expect("echo a b");
    let id = transaction.simple().to_string();
    let written = if text.contains(&id) {
        id
    } else {
        transaction.to_string()
    };
    assert!(text.contains(&written), "{text}");
    child.send(&format!("FUNCTION_PROGRESS '{written}' 1 2\n"));
    // a line of a result may be longer than any other line
    // and lines that look like the protocol are only text
    let body = format!("{}\nREND\nCHART_DEFINITION_END 1 1 1", "x".repeat(200_000));
    child.send(&format!(
        "FUNCTION_RESULT_BEGIN \"{written}\" 200 text/plain 0\n{body}\nFUNCTION_RESULT_END\n"
    ));
    let reply = call.join().unwrap();
    assert_eq!(reply.status, 200);
    assert_eq!(reply.body.trim_ascii_end(), body.as_bytes());
    let connection = parent.receivers.status(&host).unwrap().connection.unwrap();
    assert_eq!(connection.replication_answers, 0);

    let call = start(Uuid::from_u128(43));
    child.expect("echo a b");
    assert!(world.service().cancel(Uuid::from_u128(43)));
    child.expect("CANCEL");
    assert_ne!(call.join().unwrap().status, 200);

    let call = start(Uuid::from_u128(44));
    child.expect("echo a b");
    drop(child);
    assert_ne!(call.join().unwrap().status, 200);
    eventually("the function is not available", || {
        !functions.available("echo")
    });
}

/// It takes no requests, so they pile up.
#[test]
fn a_child_that_does_not_read_is_disconnected() {
    use nd_functions::{Access, Request};
    let parent = Parent::new(Options::default());
    let mut child = RawChild::accepted(&parent, RAW);
    child.send("FUNCTION GLOBAL \"echo\" 10 \"help\" \"top\" \"0xFFFF\" 100 1\n");
    let host = parent.host(RAW).unwrap();
    let functions = parent.world.functions(&host);
    eventually("the function", || functions.available("echo"));
    let payload = format!("\"{}\"", "x".repeat(8 << 20)).into_bytes();
    let calls: Vec<_> = (0..12)
        .map(|_| {
            let (world, functions, payload) =
                (parent.world.clone(), functions.clone(), payload.clone());
            parent.spawn(async move {
                let request = Request {
                    command: b"echo",
                    access: Access(u32::MAX),
                    payload: Some(payload),
                    timeout_s: 60,
                    ..Request::default()
                };
                world.service().call(&functions, request, &()).await.status
            })
        })
        .collect();
    eventually("it is gone", || !parent.endings().is_empty());
    assert_eq!(parent.endings(), [Reason::BUFFER_OVERFLOW]);
    for call in calls {
        assert_ne!(parent.block_on(call).unwrap(), 200);
    }
}

/// child -> parent -> grandparent, and the connections break on both sides of the parent.
#[test]
fn a_parent_passes_its_children_on() {
    const GRANDPARENT: &str = "66666666-6666-6666-6666-666666666666";
    let top = Parent::new(Options {
        guid: GRANDPARENT,
        ..Options::default()
    });
    let middle = Parent::new(
        Options::default()
            .with("proxy enabled", "yes")
            .with("proxy destination", top.address.to_string())
            .with("proxy api key", KEY),
    );
    let child = Child::new(conf(&middle.address.to_string()));
    let charts = [chart(&child.local, "a", 2), chart(&child.local, "b", 1)];
    for chart in &charts {
        fill(chart, 6000);
    }
    let all_live = || is_live(&middle, &child) && is_live(&top, &child);
    run(&charts, all_live);
    for broken in [&middle, &top] {
        let host = broken.host(child::LOCAL).unwrap();
        let limit = Duration::from_secs(20);
        assert!(
            broken
                .receivers
                .disconnect(&host, Reason::SIGNALED_TO_STOP, limit)
        );
        run(&charts, all_live);
    }
    assert_same(&middle, &child, &charts);
    assert_same(&top, &child, &charts);
    let host = top.host(child::LOCAL).unwrap();
    assert_eq!(host.info().system.hops, 2);
    // the path is known to everybody
    let ids = |json: &str| {
        let path: serde_json::Value = serde_json::from_str(json).unwrap();
        let agents = path["streaming_path"].as_array().unwrap().clone();
        agents
            .iter()
            .map(|a| a["host_id"].to_string())
            .collect::<Vec<_>>()
    };
    eventually("the child knows its path", || {
        let link = child.sender.link(&child.local);
        let agent = Default::default();
        ids(&link.path_json(&child.local, &agent, Default::default(), wall())).len() == 3
    });
    // the end of a child is the end of its stream to the grandparent
    child.sender.stop(&child.local, Reason::SHUTDOWN);
    eventually("nobody streams", || top.receivers.connected() == 0);
    // the middle says that its child left, not why, and counts only what a connection sends
    let passed_on = middle.host(child::LOCAL).unwrap();
    let sent = middle.sender.status(&passed_on).unwrap();
    assert_eq!(sent.reason, Reason::RECEIVER_LEFT);
    assert!(!sent.parents.is_empty());
    for parent in &sent.parents {
        assert_eq!(parent.last_handshake, Reason::RECEIVER_LEFT);
    }
    assert_eq!(sent.traffic, Default::default());
}

#[test]
fn encrypted() {
    let made = rcgen::generate_simple_self_signed(vec!["parent.example".into()]).unwrap();
    let file =
        |end: &str| std::env::temp_dir().join(format!("nd-receive-{}.{end}", Uuid::new_v4()));
    let (key, certificate) = (file("key"), file("pem"));
    std::fs::write(&key, made.signing_key.serialize_pem()).unwrap();
    std::fs::write(&certificate, made.cert.pem()).unwrap();
    let parent = Parent::new(Options {
        tls: Some(nd_http::TlsConfig {
            key: key.clone(),
            certificate: certificate.clone(),
            version: "1.3".into(),
            ciphers: "none".into(),
        }),
        ..Options::default()
    });
    std::fs::remove_file(key).unwrap();
    std::fs::remove_file(certificate).unwrap();
    let settings: StreamConf = conf(&format!("{}:SSL", parent.address));
    let child = Child::new(settings);
    let charts = [chart(&child.local, "a", 2)];
    fill(&charts[0], 9000);
    run(&charts, || is_live(&parent, &child));
    assert_same(&parent, &child, &charts);
    let host = parent.host(child::LOCAL).unwrap();
    assert!(
        parent
            .receivers
            .status(&host)
            .unwrap()
            .connection
            .unwrap()
            .tls
    );
}

/// Many that connected before it say nothing, and it is read all the same. Would each of them have a turn of a second, a few
/// at a time, it took longer than this waits.
#[test]
fn no_child_waits_for_another() {
    const SILENT: usize = 60;
    let parent = Parent::new(Options::default());
    let started = Instant::now();
    let _silent: Vec<_> = (0..SILENT as u128)
        .map(|n| RawChild::accepted(&parent, &Uuid::from_u128(0x3000 + n).to_string()))
        .collect();
    let mut child = RawChild::accepted(&parent, RAW);
    let now = wall();
    child.send(CHART);
    child.send(&format!("CHART_DEFINITION_END {} {now} {now}\n", now - 50));
    child.expect("REPLAY_CHART");
    let took = started.elapsed();
    assert!(took < Duration::from_secs(10), "{took:?}");
    assert_eq!(parent.receivers.connected(), SILENT + 1);
}

/// They come and go at the same time.
#[test]
fn many_children() {
    let parent = Parent::new(Options::default());
    std::thread::scope(|scope| {
        for number in 0..40u128 {
            let parent = &parent;
            scope.spawn(move || {
                let guid = Uuid::from_u128(0x1000 + number).to_string();
                for _ in 0..5 {
                    let mut child = RawChild::accepted(parent, &guid);
                    let now = wall();
                    child.send(CHART);
                    child.send(&format!("CHART_DEFINITION_END {} {now} {now}\n", now - 50));
                    child.expect("REPLAY_CHART");
                    drop(child);
                    let host = parent.host(&guid).unwrap();
                    eventually("it is gone", || !host.is_online());
                    eventually("nobody holds it", || {
                        parent.receivers.status(&host).unwrap().connection.is_none()
                    });
                    // the daemon may still hear of the end
                    std::thread::sleep(Duration::from_millis(50));
                }
            });
        }
    });
    eventually("all are gone", || parent.receivers.connected() == 0);
    assert_eq!(parent.endings().len(), 200);
}

/// The lines of this test binary that carry a message id, as the logs see them: with what their spans give.
#[derive(Clone, Default)]
struct Logged(Arc<parking_lot::Mutex<Vec<String>>>);

impl std::io::Write for Logged {
    fn write(&mut self, line: &[u8]) -> std::io::Result<usize> {
        let text = String::from_utf8_lossy(line);
        if text.contains("msg_id") {
            self.0.lock().push(text.into_owned());
        }
        Ok(line.len())
    }
    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

impl Logged {
    fn has(&self, what: &[&str]) -> bool {
        let lines = self.0.lock();
        lines
            .iter()
            .any(|line| what.iter().all(|part| line.contains(part)))
    }
}

#[test]
fn logs_of_both_sides_have_their_message_id() {
    let logged = Logged::default();
    let writer = logged.clone();
    let subscriber = tracing_subscriber::fmt()
        .with_ansi(false)
        .with_writer(move || writer.clone())
        .finish();
    // the lines come from the threads of both daemons
    tracing::subscriber::set_global_default(subscriber).unwrap();
    let from_child = nd_log::msgid::STREAMING_FROM_CHILD;
    let to_parent = nd_log::msgid::STREAMING_TO_PARENT;

    let parent = Parent::new(Options::default());
    RawChild::new(&parent, &query(RAW).replace(KEY, RAW));
    let refused = [from_child, "code=403", "rejecting streaming connection"];
    eventually("the refusal", || logged.has(&refused));
    assert!(logged.has(&[from_child, "code=403", "source=\"access\""]));

    let child = Child::new(conf(&parent.address.to_string()));
    // streaming starts with the first chart
    fill(&chart(&child.local, "a", 1), 10);
    eventually("connected", || parent.receivers.connected() == 1);
    let connected = [from_child, "code=204", "a child is connected"];
    eventually("the parent says so", || logged.has(&connected));
    assert!(logged.has(&[from_child, "source=\"access\"", "msg:'connected"]));
    let streaming = [to_parent, "streaming to a parent"];
    eventually("the child says so", || logged.has(&streaming));

    child.sender.stop(&child.local, Reason::SHUTDOWN);
    let left = [to_parent, "sender disconnected from parent"];
    eventually("the child leaves", || logged.has(&left));
    eventually("the parent notes it", || {
        logged.has(&[from_child, "a child is disconnected"])
    });
}
