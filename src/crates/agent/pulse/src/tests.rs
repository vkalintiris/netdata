// SPDX-License-Identifier: GPL-3.0-or-later
//! The charts of `Pulse::collect` in a recorder, over a made-up process, streaming and figures.

mod definitions;
mod exporting;
mod ml;
mod nodes;
mod requests;
mod resources;
mod threads;

use std::{
    sync::{Arc, Mutex},
    time::Duration,
};

use nd_collect::{Cx, Recorded, Recorder, Tick};
use nd_model::{Host, Hosts, Replicating, Settings};
use nd_model_test::{LOCAL, host_spec};
use nd_stream_proto::handshake::HandshakeReason;
use nd_sys::{ProcessMemory, Thread};

use super::{process::Source, *};

const T0: i64 = 1_700_000_000;
const CHILD: &str = "22222222-2222-2222-2222-222222222222";
const ARCHIVED: &str = "33333333-3333-3333-3333-333333333333";

/// Localhost, a child that is connected and one that is only in the database.
fn hosts() -> (Arc<Hosts>, Arc<Host>, Arc<Host>) {
    let hosts = Hosts::new(Settings::default(), Arc::new(()));
    let local = hosts
        .define_localhost(&host_spec(LOCAL, "here"), T0)
        .unwrap();
    let child = hosts
        .define_host(&host_spec(CHILD, "there"), T0)
        .unwrap()
        .clone();
    hosts
        .define_archived_host(&host_spec(ARCHIVED, "gone"), Default::default(), T0, T0)
        .unwrap();
    (hosts, local, child)
}

struct Fake {
    session: Option<ChildSession>,
    bytes: u64,
    refused: Refused,
}

impl Streaming for Fake {
    fn is_parent(&self) -> bool {
        true
    }
    fn is_child(&self) -> bool {
        true
    }
    fn child(&self, host: &Host) -> Option<Child> {
        (&*host.machine_guid_text.to_string() == CHILD).then_some(Child {
            bytes_in: self.bytes,
            bytes_out: self.bytes / 10,
            refused: self.refused,
            session: self.session,
        })
    }
    fn parent(&self, host: &Host) -> Option<ParentLink> {
        host.is_localhost.then_some(ParentLink {
            state: Some(Outbound::Running),
            connections: 2,
            bytes_sent: 500,
        })
    }
    fn inbound_endings(&self) -> (u64, Vec<(HandshakeReason, u64)>) {
        (7, vec![(HandshakeReason(-4), 2), (HandshakeReason(-13), 3)])
    }
    fn outbound_endings(&self) -> Vec<(HandshakeReason, u64)> {
        vec![(HandshakeReason(-99), 1)]
    }
}

/// A child begins to stream. Gives the id of the connection.
fn attach(hosts: &Arc<Hosts>) -> u32 {
    let pin = hosts.define_host(&host_spec(CHILD, "there"), T0).unwrap();
    pin.attach(T0).unwrap()
}

fn running() -> Fake {
    Fake {
        session: Some(ChildSession {
            replicates: true,
            replicating: Replicating { now: 0, started: 1 },
        }),
        bytes: 1000,
        refused: Refused::default(),
    }
}

fn cx(recorder: &Recorder, second: u64) -> Cx<'_> {
    Cx {
        sink: recorder,
        tick: Tick {
            now: (T0 as u64 + second) * 1_000_000,
            uptime: Duration::from_secs(100 + second),
            elapsed: Duration::from_secs(1),
            update_every: 1,
        },
    }
}

type Threads = Vec<(u64, &'static str, u64, u64)>;

/// A process with the named threads, each with these microseconds of user and system time.
#[derive(Clone, Default)]
struct Made(Arc<Mutex<Threads>>);

impl Source for Made {
    fn memory(&self) -> ProcessMemory {
        ProcessMemory {
            resident: Some(1000 * 1024),
            anonymous: Some(600 * 1024),
            file: Some(400 * 1024),
            shared: Some(0),
            swap: Some(0),
            threads: Some(3),
        }
    }
    fn open_files(&self) -> Option<u64> {
        Some(1)
    }
    fn threads(&self, visit: &mut dyn FnMut(Thread<'_>)) {
        for (id, name, user, system) in self.0.lock().unwrap().iter() {
            visit(Thread {
                id: *id,
                name,
                user: *user,
                system: *system,
            });
        }
    }
}

fn figures() -> Figures {
    Figures {
        health_queries: 5,
        queried: vec![(
            QuerySource::Replication,
            Queried {
                queries: 2,
                points_read: 30,
                points_generated: 10,
            },
        )],
        statsd_bytes: Some((10, 0)),
        cloud: Some(Cloud::default()),
        memory: Memory {
            rrd: Some(1000),
            ..Memory::default()
        },
        memory_available: Some(1 << 30),
        dbengine: Some(Dbengine {
            ..Dbengine::default()
        }),
        sqlite: Some(nd_sqlite::CountersSnapshot {
            queries: 3,
            ok: 2,
            failed: 1,
            rows: 4,
            ..Default::default()
        }),
        registry: Some(nd_registry::Statistics::default()),
        ml: Some(Ml {
            counters: Arc::default(),
            bytes: 7,
        }),
        runtimes: vec![Runtime {
            name: "main",
            workers: 4,
            alive_tasks: 10,
            queued_tasks: 1,
            busy_us: 2_000_000,
        }],
        queues: vec![Queue {
            name: "ml",
            depth: Some(3),
            dropped: None,
        }],
        failures: Failures {
            panics: 1,
            restarts: 2,
        },
    }
}

struct Daemon {
    pulse: Pulse,
    recorder: Arc<Recorder>,
    process: Made,
    hosts: Arc<Hosts>,
    child: Arc<Host>,
}

fn daemon(extended: bool) -> Daemon {
    let (hosts, _, child) = hosts();
    let process = Made::default();
    *process.0.lock().unwrap() = vec![(1, "netdata", 100, 50), (2, "P[proc]", 10, 0)];
    Daemon {
        pulse: Pulse::of(
            Box::new(process.clone()),
            hosts.clone(),
            extended,
            Arc::default(),
        ),
        recorder: Recorder::new(),
        process,
        hosts,
        child,
    }
}

impl Daemon {
    fn collect(&mut self, second: u64, figures: &Figures, streaming: Option<&dyn Streaming>) {
        self.pulse
            .collect(&cx(&self.recorder, second), figures, streaming);
    }
    fn chart(&self, id: &str) -> Recorded {
        self.recorder
            .chart(id)
            .unwrap_or_else(|| panic!("no chart {id}"))
    }
    fn value(&self, id: &str, dimension: &str) -> i64 {
        self.chart(id).value(dimension).unwrap()
    }
}
