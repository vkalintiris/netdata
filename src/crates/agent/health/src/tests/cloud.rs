// SPDX-License-Identifier: GPL-3.0-or-later
//! What Netdata Cloud gets and asks.

use std::{
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering},
    },
    time::Duration,
};

use nd_base::lock;
use nd_model::Host;
use netdata_health_engine::cloud::Request as Asked;
use uuid::Uuid;

use crate::{
    Cloud, Delivery, ToCloud,
    busy::Db,
    sql::each,
    tests::{
        daemon::{Daemon, RAISED, directory},
        harness::Setup,
    },
};

pub(super) const CLAIM: Uuid = Uuid::from_u128(0x22);

pub(super) const NODE: Uuid = Uuid::from_u128(0x11);

/// Counts messages, and takes them unless told otherwise.
#[derive(Default)]
pub(super) struct Server {
    pub(super) refuses: AtomicBool,
    pub(super) is_away: AtomicBool,
    pub(super) got: Mutex<Vec<String>>,
}

impl Cloud for Server {
    fn is_online(&self) -> bool {
        !self.is_away.load(Ordering::Relaxed)
    }
    fn claim_id(&self) -> Option<Uuid> {
        Some(CLAIM)
    }
    fn knows(&self, host: &Host) -> bool {
        host.node_id.load().is_some()
    }
    fn send(&self, message: ToCloud<'_>) -> Delivery {
        if self.refuses.load(Ordering::Relaxed) || !self.is_online() {
            return Delivery::Refused;
        }
        lock(&self.got).push(match message {
            ToCloud::Log(entry) => format!("event {}", entry.status),
            ToCloud::Snapshot(all) => format!("snapshot of {}", all.alarms.len()),
            ToCloud::Definition(of) => format!("definition {}", of.config.is_some()),
        });
        Delivery::Taken
    }
    fn tell_state(&self, _: &Arc<Host>, _: Duration) {}
}

#[test]
fn cloud_gets_events_snapshots_and_definitions() {
    let directory = directory(RAISED);
    let server = Arc::new(Server::default());
    let got = || std::mem::take(&mut *lock(&server.got));
    let mut daemon = Daemon::new(Setup {
        cloud: server.clone(),
        ..Setup::new(directory.path())
    });
    let health = daemon.stage.health.clone();
    daemon.stage.local.node_id.store(Some(Arc::new(NODE)));
    let stream = |version| {
        health.ask(Asked::Stream {
            node: NODE.to_string(),
            version,
        })
    };

    // nothing before Cloud asks
    daemon.run(5, 15);
    assert_eq!(got(), [] as [String; 0]);
    stream(12345);
    daemon.run(3, 15);
    assert_eq!(got(), ["snapshot of 1"]);
    let state = health.cloud_state(&daemon.stage.local);
    assert!(state.is_streaming && state.version != 0);

    // the sums are the same: nothing to send
    stream(state.version);
    daemon.run(3, 15);
    assert_eq!(got(), [] as [String; 0]);

    let warning = netdata_health_engine::cloud::Status::Warning as i32;
    let clear = netdata_health_engine::cloud::Status::Clear as i32;
    // an alert that is well again can be raised a moment later: Cloud hears of it after 10 seconds
    daemon.run(5, 1);
    assert_eq!(got(), [] as [String; 0]);
    daemon.run(10, 1);
    assert_eq!(got(), [format!("event {clear}")]);

    // it is not taken: it comes again
    server.refuses.store(true, Ordering::Relaxed);
    daemon.run(5, 15);
    server.refuses.store(false, Ordering::Relaxed);
    daemon.run(2, 15);
    assert_eq!(got(), [format!("event {warning}")]);

    // without a connection the alerts go on; the comparison after it finds what is missing
    server.is_away.store(true, Ordering::Relaxed);
    daemon.run(5, 1);
    server.is_away.store(false, Ordering::Relaxed);
    let before = health.cloud_state(&daemon.stage.local).version;
    health.ask(Asked::Check {
        node: NODE.to_string(),
        claim: CLAIM.to_string(),
        version: before + 1,
    });
    daemon.run(4, 1);
    let after = got();
    assert!(after.contains(&"snapshot of 1".to_owned()), "{after:?}");

    let hash = {
        let conn = daemon.stage.database.lock().unwrap();
        let mut hash = None;
        each(
            Db::patient(&conn),
            "SELECT hash_id FROM alert_hash",
            &[],
            |row| hash = row.id(0),
        )
        .unwrap();
        Uuid::from_bytes(hash.unwrap()).to_string()
    };
    health.ask(Asked::Definition { hash });
    assert_eq!(got(), ["definition true"]);
    assert!(!health.take(b"SomethingElse", b""));
}
