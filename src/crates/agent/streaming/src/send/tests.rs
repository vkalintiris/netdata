// SPDX-License-Identifier: GPL-3.0-or-later
//! A child with a model and a parent of a few hundred lines, over real sockets.

pub mod child;
mod faults;
mod parent;

use std::{
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    time::Duration,
};

use nd_base::Seconds;
use nd_model::Chart;
use nd_plugin_proto::write;
use nd_stream_proto::{Capabilities, handshake::HandshakeReason};
use uuid::Uuid;

use self::{
    child::{Child, chart, collect, conf, dimension, eventually, point, stored, wall},
    parent::{Parent, info},
};
use super::{Ban, State};
use crate::News;

/// Waits until the parent has the newest samples, then compares everything.
fn assert_same(parent: &Parent, charts: &[Arc<Chart>]) {
    for chart in charts {
        let here = stored(chart);
        let is_there = || {
            let seen = parent.seen.lock();
            let known = seen.charts.get(&*chart.id);
            here.iter().all(|(id, samples)| {
                let last = |samples: &child::Samples| samples.keys().next_back().copied();
                known
                    .and_then(|known| known.dimensions.get(id))
                    .and_then(last)
                    == last(samples)
            })
        };
        eventually(&format!("all of {} arrives", &*chart.id), is_there);
        let seen = parent.seen.lock();
        for (id, samples) in &here {
            let there = &seen.charts[&*chart.id].dimensions[id];
            // the sample at the first second of retention has its start before it, and parents ask for what comes after
            let missing: Vec<_> = samples
                .iter()
                // the storage does not give small numbers back to the last bit
                .filter(|(time, value)| {
                    let there = there.get(time);
                    there.is_none_or(|there| (there - *value).abs() > 1e-9 * value.abs())
                })
                .map(|(time, value)| (time, value, there.get(time)))
                .collect();
            assert!(
                missing.is_empty(),
                "{} {id}: {} of {} differ, from {:?} to {:?}; the child has {:?}",
                &*chart.id,
                missing.len(),
                samples.len(),
                missing.first(),
                missing.last(),
                samples.first_key_value(),
            );
        }
    }
    assert_eq!(parent.seen.lock().breaches, Vec::<String>::new());
}

fn run_until_live(child: &Child, chart: &Arc<Chart>, collect: fn(&Arc<Chart>, Seconds) -> bool) {
    let mut now = chart.last_updated().max(wall() - 5000);
    eventually("the chart is live", || {
        now += 1;
        collect(chart, now);
        // not faster than so, or the samples would come from the future
        std::thread::sleep(Duration::from_millis(1));
        child
            .sender
            .status(&child.local)
            .is_some_and(|status| status.state == State::Running)
    });
}

#[test]
fn history_then_live() {
    let parent = Parent::new();
    let child = Child::new(conf(&parent.text()));
    let chart = chart(&child.local, "a", 3);
    let start = wall() - 10_000;
    for at in start..start + 3000 {
        collect(&chart, at);
    }
    run_until_live(&child, &chart, collect);
    for at in 1..500 {
        collect(&chart, chart.last_updated() + at % 7);
    }
    assert_same(&parent, &[chart]);
    let status = child.sender.status(&child.local).unwrap();
    assert_eq!(status.reason, HandshakeReason::CONNECTED);
    assert_eq!((status.replicating.now, status.replicating.started), (0, 1));
    assert!(status.traffic.data > 0 && status.traffic.replication > 0);
    assert_eq!(status.hops, 1);
    let counters = child.sender.counters();
    assert_eq!(
        (counters.connection_attempts, counters.info_requests),
        (1, 1)
    );
    assert!(child.sender.info_failures().is_empty());
    // the reply and a request for history
    assert!(status.received > 50 && status.received == counters.received);
    // each answer queries each of the 3 dimensions, and the history comes in as many answers as the buffer takes
    assert!(counters.replication_queries >= 3 && counters.replication_queries.is_multiple_of(3));
    assert!(counters.replication_points_read >= 3000);
    assert!(counters.replication_points_generated >= 3000);
}

/// We pass on the samples of a child whose clock is ahead of ours.
#[test]
fn points_ahead_of_our_clock_are_in_the_history() {
    let parent = Parent::new();
    let child = Child::new(conf(&parent.text()));
    let chart = chart(&child.local, "a", 2);
    let ahead = wall() + 30;
    for at in ahead - 200..=ahead {
        assert!(point(&chart, at));
    }
    let state = || child.sender.status(&child.local).map(|status| status.state);
    eventually("the host is connected", || state() == Some(State::Waiting));
    // the first point after that defines the chart
    assert!(point(&chart, ahead + 1));
    eventually("the chart is live", || state() == Some(State::Running));
    for at in 2..=4 {
        assert!(point(&chart, ahead + at));
    }
    assert_same(&parent, &[chart]);
}

/// Several threads collect, charts and dimensions come and go, and the connection is cut again and again.
/// The parent asks for the history of an obsolete chart too, and its answer may come after the chart is back.
#[test]
fn a_chart_that_comes_back_at_once_loses_nothing() {
    for collect in [collect, point] {
        let parent = Parent::new();
        let child = Child::new(conf(&parent.text()));
        let chart = chart(&child.local, "a", 2);
        assert!(collect(&chart, wall() - 5000));
        run_until_live(&child, &chart, collect);
        for _ in 0..300 {
            chart.set_obsolete(wall());
            for _ in 0..3 {
                assert!(collect(&chart, chart.last_updated() + 1));
            }
        }
        assert_same(&parent, &[chart]);
    }
}

fn storm(capabilities: Capabilities, collect: fn(&Arc<Chart>, Seconds) -> bool) {
    const THREADS: usize = 6;
    const POINTS: Seconds = 6000;
    let parent = Parent::new();
    *parent.capabilities.lock() = capabilities;
    let child = Child::new(conf(&parent.text()));
    let start = wall() - 10_000;
    let is_done = AtomicBool::new(false);
    let mut charts = Vec::new();
    std::thread::scope(|scope| {
        let workers: Vec<_> = (0..THREADS)
            .map(|worker| {
                let host = &child.local;
                scope.spawn(move || {
                    let charts: Vec<_> = (0..4)
                        .map(|number| chart(host, &format!("t{worker}c{number}"), 3))
                        .collect();
                    for at in start..start + POINTS {
                        for (number, chart) in charts.iter().enumerate() {
                            collect(chart, at);
                            // a chart that gets a dimension is defined and replicated again
                            if number == 1 && at % 1500 == 0 {
                                let count = chart.dimensions().len();
                                dimension(chart, count);
                            }
                            // an obsolete chart comes back with its next sample
                            if number == 2 && at % 700 == 0 {
                                chart.set_obsolete(at);
                            }
                        }
                        if at % 100 == 0 {
                            // short-lived charts
                            let gone = self::chart(host, &format!("t{worker}gone{at}"), 1);
                            collect(&gone, at);
                            collect(&gone, at + 1);
                            gone.set_obsolete(at);
                            if at % 200 == 0 {
                                gone.remove();
                            }
                            std::thread::sleep(Duration::from_millis(40));
                        }
                    }
                    charts
                })
            })
            .collect();
        scope.spawn(|| {
            let mut size = 1;
            parent.budget.store(0, Ordering::Relaxed);
            while !is_done.load(Ordering::Relaxed) {
                // the last connection used it up, so this is for the next one
                if parent.budget.load(Ordering::Relaxed) <= 0 {
                    parent.budget.store(size, Ordering::Relaxed);
                    size = (size * 7 + 3) % 400_000;
                }
                std::thread::sleep(Duration::from_millis(1));
            }
            parent.budget.store(i64::MAX, Ordering::Relaxed);
        });
        for worker in workers {
            charts.extend(worker.join().unwrap());
        }
        is_done.store(true, Ordering::Relaxed);
    });
    let connections = child.sender.status(&child.local).unwrap().connections;
    assert!(connections > 5, "only {connections} connections");
    // one more, so that charts with a cut definition are told again
    for chart in &charts {
        collect(chart, start + POINTS);
    }
    eventually("a chart waits for its turn", || {
        for chart in &charts {
            collect(chart, chart.last_updated() + 1);
        }
        std::thread::sleep(Duration::from_millis(20));
        let status = child.sender.status(&child.local).unwrap();
        status.state == State::Running
    });
    assert_same(&parent, &charts);
}

#[test]
fn storm_of_collected_samples() {
    storm(Capabilities::ours(Capabilities::empty()), collect);
}

#[test]
fn storm_of_points() {
    storm(Capabilities::ours(Capabilities::empty()), point);
}

#[test]
fn storm_with_an_old_parent() {
    let old = Capabilities::IEEE754 | Capabilities::SLOTS | Capabilities::COMPRESSIONS;
    storm(Capabilities::ours(old), collect);
}

#[test]
fn parents_that_interpolate_get_collected_values() {
    let parent = Parent::new();
    *parent.capabilities.lock() = Capabilities::ours(Capabilities::INTERPOLATED);
    let child = Child::new(conf(&parent.text()));
    let chart = chart(&child.local, "a", 2);
    run_until_live(&child, &chart, collect);
    let before = parent.seen.lock().charts["system.a"].collected;
    let last = chart.last_updated();
    for at in 1..=10 {
        collect(&chart, last + at);
    }
    eventually("the samples arrive", || {
        parent.seen.lock().charts["system.a"].collected >= before + 20
    });
    assert_eq!(parent.seen.lock().breaches, Vec::<String>::new());
}

#[test]
fn a_full_buffer_ends_the_connection() {
    let parent = Parent::new();
    let mut settings = conf(&parent.text());
    settings.buffer_max_size = 100_000;
    settings.compression_enabled = false;
    *parent.capabilities.lock() = Capabilities::ours(Capabilities::COMPRESSIONS);
    let child = Child::new(settings);
    let chart = chart(&child.local, "a", 50);
    run_until_live(&child, &chart, collect);
    parent.is_stuck.store(true, Ordering::Relaxed);
    eventually("the buffer is full", || {
        for _ in 0..20 {
            collect(&chart, chart.last_updated() + 1);
        }
        let endings = child.sender.endings();
        endings
            .iter()
            .any(|(reason, _)| *reason == HandshakeReason::BUFFER_OVERFLOW)
    });
    parent.is_stuck.store(false, Ordering::Relaxed);
    run_until_live(&child, &chart, collect);
    assert_same(&parent, &[chart]);
}

#[test]
fn the_host_introduces_itself() {
    let parent = Parent::new();
    let child = Child::new(conf(&parent.text()));
    child.local.change_labels(|labels| {
        labels.add("role", "test", nd_model::LabelSource::CONFIG);
    });
    let chart = chart(&child.local, "a", 1);
    run_until_live(&child, &chart, collect);
    let has = |what: &str| {
        parent
            .seen
            .lock()
            .lines
            .iter()
            .any(|line| line.contains(what))
    };
    eventually("labels", || has("role") && has("OVERWRITE"));
    eventually("the interface", || has("_stream_egress_iface"));
    eventually("the claim id", || {
        has("00000000-0000-0000-0000-00000000004d")
    });
    eventually("the path", || has("streaming_path"));
    let request = parent.seen.lock().requests[1].clone();
    assert!(
        request.contains(child::KEY) && request.contains(child::LOCAL),
        "{request}"
    );

    let model = b"JSON ML_MODEL\n{\"a\":1}\nJSON_PAYLOAD_END\n";
    let known = &chart.dimensions()[0];
    assert!(child.sender.send_model(&chart, known, model));
    eventually("the model", || has("MlModel"));
    let unknown = self::chart(&child.local, "b", 1);
    assert!(
        !child
            .sender
            .send_model(&unknown, &unknown.dimensions()[0], model)
    );

    let mut node = Vec::new();
    write::node_id(
        &mut node,
        &Uuid::from_u128(5).to_string(),
        &Uuid::from_u128(6).to_string(),
        "https://example.com",
    );
    parent.send(&node);
    eventually("the node id is ours", || {
        child.local.node_id.load_full().as_deref() == Some(&Uuid::from_u128(6))
    });
    eventually("our child hears of it", || {
        let news = child.world.news.lock();
        news.contains(&News::NodeId) && news.contains(&News::Path)
    });
    assert_eq!(
        child.sender.link(&child.local).claim_of_parent(),
        Some(Uuid::from_u128(5))
    );
    let claim = || child.sender.link(&child.local).claim_of_parent();
    let mut unclaimed = Vec::new();
    let nil = Uuid::nil().to_string();
    write::node_id(&mut unclaimed, &nil, &nil, "https://example.org");
    child.world.news.lock().clear();
    parent.send(&unclaimed);
    eventually("the claim is forgotten", || claim().is_none());
    eventually("our child hears of that too", || {
        child.world.news.lock().contains(&News::NodeId)
    });
    let node_id = child.local.node_id.load_full();
    assert_eq!(node_id.as_deref(), Some(&Uuid::from_u128(6)));
    parent.send(&node);
    eventually("it is claimed again", || claim().is_some());
    child.sender.stop(&child.local, HandshakeReason::SHUTDOWN);
    eventually("the parent is forgotten", || {
        child.sender.link(&child.local).claim_of_parent().is_none()
    });
}

#[test]
fn functions_run_for_the_parent() {
    use nd_functions::{Definition, Invocation, Origin, Provider, Reply, Responder, ResultFormat};
    struct Echo;
    impl Provider for Echo {
        fn start(&self, call: Invocation, responder: Responder) {
            responder.progress(1, 2);
            std::thread::spawn(move || {
                if call.command.contains("wait") {
                    while !call.cancelled.is_cancelled() {
                        std::thread::sleep(Duration::from_millis(1));
                    }
                }
                std::thread::sleep(Duration::from_millis(20));
                responder.respond(Reply {
                    status: 200,
                    format: ResultFormat::Json,
                    expires: 0,
                    body: call.command.into_bytes(),
                });
            });
        }
    }
    let parent = Parent::new();
    let child = Child::new(conf(&parent.text()));
    let definition = Definition {
        name: b"echo",
        help: b"says it again",
        tags: b"",
        timeout_s: 10,
        priority: 0,
        version: 0,
        access: Default::default(),
    };
    let functions = &child.world.functions;
    assert!(functions.register(Origin::Plugin, definition, Arc::new(Echo)));
    let chart = chart(&child.local, "a", 1);
    run_until_live(&child, &chart, collect);
    let has = |what: &str| {
        parent
            .seen
            .lock()
            .lines
            .iter()
            .any(|line| line.contains(what))
    };
    eventually("the function is listed", || has("\"echo\""));
    let call = |id: u128, function: &str| {
        let mut out = Vec::new();
        let call = write::FunctionCall {
            transaction: Uuid::from_u128(id).to_string().into_bytes().leak(),
            timeout_s: 10,
            function: function.as_bytes(),
            access: Default::default(),
            source: b"test",
        };
        write::call_function(&mut out, &call, None);
        parent.send(&out);
    };
    call(1, "echo hello");
    eventually("the answer", || has("echo hello"));
    eventually("the progress", || has("FUNCTION_PROGRESS"));
    call(2, "nothing");
    eventually("no such function", || has("404"));
    call(3, "echo wait");
    eventually("it runs", || child.world.service.running() == 1);
    let mut cancel = Vec::new();
    write::call_cancel(&mut cancel, Uuid::from_u128(3).to_string().as_bytes());
    parent.send(&cancel);
    eventually("it was cancelled", || child.world.service.running() == 0);
    // the end of the connection ends the calls of its parent
    call(4, "echo wait");
    eventually("it runs", || child.world.service.running() == 1);
    child.sender.stop(&child.local, HandshakeReason::SHUTDOWN);
    eventually("nobody waits for it", || child.world.service.running() == 0);
}

#[test]
fn only_selected_charts_are_sent() {
    let parent = Parent::new();
    let mut settings = conf(&parent.text());
    settings.send_charts_matching = Some("!system.no* *".into());
    let child = Child::new(settings);
    let (yes, no) = (chart(&child.local, "yes", 1), chart(&child.local, "no", 1));
    run_until_live(&child, &yes, collect);
    for at in 1..50 {
        collect(&no, yes.last_updated() + at);
        collect(&yes, yes.last_updated() + at);
    }
    assert_same(&parent, &[yes]);
    assert!(!parent.seen.lock().charts.contains_key("system.no"));
    // it is not waited for either
    assert!(!no.is_replicating());
}

#[test]
fn the_parent_with_the_newest_samples_is_used() {
    let id = "99999999-9999-9999-9999-999999999999";
    let (old, new, origin) = (Parent::new(), Parent::new(), Parent::new());
    *old.info.lock() = info(id, 1000, "archived", "archived");
    *new.info.lock() = info(id, 5000, "archived", "archived");
    *origin.info.lock() = info(id, 9000, "localhost", "online");
    let destination = [&old, &new, &origin].map(Parent::text).join(" ");
    let child = Child::new(conf(&destination));
    let chart = chart(&child.local, "a", 1);
    run_until_live(&child, &chart, collect);
    let status = child.sender.status(&child.local).unwrap();
    assert_eq!(status.destination, new.text());
    let banned = &status.parents[1];
    assert_eq!(banned.ban, Some(Ban::Origin));
    assert_eq!(banned.last_handshake, HandshakeReason::PARENT_IS_LOCALHOST);

    // the other one takes over
    *new.refusal.lock() = Some("no".into());
    new.budget.store(0, Ordering::Relaxed);
    eventually("the old one is used", || {
        collect(&chart, chart.last_updated() + 1);
        old.seen.lock().charts.contains_key("system.a")
    });
}

/// The data and the alerts of a host wait at the parent for its return, so it does not wait when the connection lasted.
#[test]
fn a_connection_that_lasted_is_made_again_at_once() {
    let parent = Parent::new();
    let mut settings = conf(&parent.text());
    // 2 seconds, as the tests count them in milliseconds
    settings.reconnect_delay_s = 2000;
    let child = Child::new(settings);
    let chart = chart(&child.local, "a", 1);
    run_until_live(&child, &chart, collect);
    std::thread::sleep(Duration::from_millis(2100));
    let streams = || {
        let seen = parent.seen.lock();
        let is_stream = |request: &&String| request.starts_with("STREAM ");
        seen.requests.iter().filter(is_stream).count()
    };
    assert_eq!(streams(), 1);
    let cut = std::time::Instant::now();
    parent.budget.store(0, Ordering::Relaxed);
    eventually("the connection is cut", || {
        collect(&chart, chart.last_updated() + 1);
        parent.budget.load(Ordering::Relaxed) < 0
    });
    parent.budget.store(i64::MAX, Ordering::Relaxed);
    eventually("it connects again", || {
        collect(&chart, chart.last_updated() + 1);
        streams() > 1
    });
    // a wait of its own would be 1 to 2 seconds
    let waited = cut.elapsed();
    assert!(waited < Duration::from_millis(600), "{waited:?}");
}

#[test]
fn stopping_is_final() {
    let parent = Parent::new();
    let child = Child::new(conf("127.0.0.1:1"));
    let spec = child::host_spec("22222222-2222-2222-2222-222222222222", "grandchild");
    let pin = child.hosts.define_host(&spec, wall()).unwrap();
    let host = (*pin).clone();
    let chart = chart(&host, "a", 1);
    for at in 0..10 {
        assert!(point(&chart, wall() - 100 + at));
    }
    assert!(child.sender.status(&host).is_none(), "nobody asked for it");
    child.sender.start(&host, child::route(&parent.text()));
    eventually("it runs", || {
        point(&chart, chart.last_updated() + 1);
        child.sender.status(&host).unwrap().state == State::Running
    });
    child.sender.stop(&host, HandshakeReason::RECEIVER_LEFT);
    let status = child.sender.status(&host).unwrap();
    assert_eq!(
        (status.state, status.reason),
        (State::Disabled, HandshakeReason::RECEIVER_LEFT)
    );
    assert!(!chart.is_replicating());
    for _ in 0..10 {
        point(&chart, chart.last_updated() + 1);
    }
    std::thread::sleep(Duration::from_millis(100));
    assert_eq!(child.sender.status(&host).unwrap().state, State::Disabled);
    assert_eq!(child.sender.sending(&host).0.now, 0);

    drop(pin);
    child.hosts.remove_host(&host).unwrap();
    let is_removed = nd_model::HostFlags::REMOVED;
    assert!(host.flags().contains(is_removed));
    child.sender.start(&host, child::route(&parent.text()));
    assert_eq!(child.sender.status(&host).unwrap().state, State::Disabled);
}

/// The daemon ends: its plugins stop after this, and their charts become obsolete.
#[test]
fn after_the_close_nothing_reaches_the_parent() {
    let parent = Parent::new();
    let child = Child::new(conf(&parent.text()));
    let chart = chart(&child.local, "a", 1);
    assert!(collect(&chart, wall() - 100));
    run_until_live(&child, &chart, collect);
    child.sender.close(&child.hosts.all());
    chart.set_obsolete(wall());
    // a sample starts a host that does not run
    for _ in 0..10 {
        collect(&chart, chart.last_updated() + 1);
    }
    std::thread::sleep(Duration::from_millis(100));
    let status = child.sender.status(&child.local).unwrap();
    assert_eq!(
        (status.state, status.reason),
        (State::Disabled, HandshakeReason::SHUTDOWN)
    );
    assert!(!parent.seen.lock().charts["system.a"].is_obsolete);
}

/// The certificate has to be trusted, but may be for another name.
#[test]
fn encrypted_with_a_verified_certificate() {
    use rustls::pki_types::{PrivateKeyDer, PrivatePkcs8KeyDer};
    let made = rcgen::generate_simple_self_signed(vec!["parent.example".into()]).unwrap();
    let key = PrivateKeyDer::Pkcs8(PrivatePkcs8KeyDer::from(made.signing_key.serialize_der()));
    let provider = Arc::new(rustls::crypto::ring::default_provider());
    let config = rustls::ServerConfig::builder_with_provider(provider)
        .with_safe_default_protocol_versions()
        .unwrap()
        .with_no_client_auth()
        .with_single_cert(vec![made.cert.der().clone()], key)
        .unwrap();
    let parent = Parent::with_tls(Some(Arc::new(config)));

    let mut settings = conf(&format!("{}:SSL", parent.text()));
    settings.verify_certificate = true;
    let child = Child::new(settings.clone());
    let unknown = chart(&child.local, "a", 1);
    eventually("the certificate is refused", || {
        collect(&unknown, unknown.last_updated().max(wall() - 5000) + 1);
        std::thread::sleep(Duration::from_millis(1));
        let status = child.sender.status(&child.local);
        status.is_some_and(|status| {
            status.parents[0].last_handshake == HandshakeReason::INVALID_CERTIFICATE
        })
    });
    assert!(parent.seen.lock().requests.is_empty());

    let file = std::env::temp_dir().join(format!("nd-streaming-{}.pem", Uuid::new_v4()));
    std::fs::write(&file, made.cert.pem()).unwrap();
    settings.ca_file = Some(file.to_string_lossy().into_owned());
    let child = Child::new(settings);
    let chart = chart(&child.local, "a", 2);
    run_until_live(&child, &chart, collect);
    std::fs::remove_file(&file).unwrap();
    for at in 1..100 {
        collect(&chart, chart.last_updated() + at % 3);
    }
    assert_same(&parent, &[chart]);
    assert!(child.sender.status(&child.local).unwrap().tls);
}

#[test]
fn a_host_whose_task_a_bug_stopped_is_sent_again() {
    let parent = Parent::new();
    let child = Child::new(conf(&parent.text()));
    // asked for in the handshake
    child.world.panics.store(true, Ordering::Relaxed);
    let chart = chart(&child.local, "a", 2);
    assert!(collect(&chart, wall() - 5000));
    run_until_live(&child, &chart, collect);
    assert!(!child.world.panics.load(Ordering::Relaxed), "it failed");
    assert_same(&parent, &[chart]);
}

#[test]
fn an_answer_that_a_bug_stopped_is_asked_for_again() {
    let parent = Parent::new();
    let child = Child::new(conf(&parent.text()));
    child
        .sender
        .shared
        .replicator
        .panics
        .store(true, Ordering::Relaxed);
    let chart = chart(&child.local, "a", 2);
    let start = wall() - 5000;
    for at in start..start + 100 {
        collect(&chart, at);
    }
    run_until_live(&child, &chart, collect);
    assert_same(&parent, &[chart]);
    let status = child.sender.status(&child.local).unwrap();
    assert_eq!(status.connections, 2);
}
