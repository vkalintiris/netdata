// SPDX-License-Identifier: GPL-3.0-or-later
//! With a server in place of `apps.plugin`.

use std::{
    path::Path,
    sync::atomic::{AtomicUsize, Ordering},
};

use netipc::{
    protocol::{
        APPS_CGROUP_KNOWN, APPS_CGROUP_UNKNOWN_RETRY_LATER, AppsLookupBuilder,
        AppsLookupRequestView, NIPC_UID_UNSET, ORCHESTRATOR_DOCKER, PID_LOOKUP_KNOWN,
        PID_LOOKUP_UNKNOWN,
    },
    service::apps_lookup::{Handler, ManagedServer, ServerConfig},
};

use super::*;
use crate::cgroup::{Orchestrator, Status};

const INVOCATION: &str = "0123456789abcdef0123456789abcdef";
const LONG: Duration = Duration::from_secs(20);

/// Processes started at their PID times 100. 1 is unknown, 2 is new, and the others are in a container.
struct Server {
    running: Arc<std::sync::atomic::AtomicBool>,
    thread: Option<JoinHandle<()>>,
    asked: Arc<AtomicUsize>,
}

impl Server {
    fn start(run_dir: &Path) -> Self {
        let asked = Arc::new(AtomicUsize::new(0));
        let count = asked.clone();
        let handler = move |request: &AppsLookupRequestView<'_>,
                            answer: &mut AppsLookupBuilder<'_>| {
            for index in 0..request.item_count {
                let pid = request.item(index).unwrap();
                count.fetch_add(1, Ordering::Relaxed);
                let started = u64::from(pid) * 100;
                let added = match pid {
                    1 => answer.add(
                        PID_LOOKUP_UNKNOWN,
                        0,
                        0,
                        pid,
                        0,
                        NIPC_UID_UNSET,
                        0,
                        b"",
                        b"",
                        b"",
                        &[],
                    ),
                    2 => answer.add(
                        PID_LOOKUP_KNOWN,
                        APPS_CGROUP_UNKNOWN_RETRY_LATER,
                        0,
                        pid,
                        0,
                        0,
                        started,
                        b"web",
                        b"/docker/02",
                        b"",
                        &[],
                    ),
                    _ => answer.add(
                        PID_LOOKUP_KNOWN,
                        APPS_CGROUP_KNOWN,
                        ORCHESTRATOR_DOCKER,
                        pid,
                        0,
                        0,
                        started,
                        b"web",
                        b"/docker/01",
                        b"shop",
                        &[(b"team", b"blue")],
                    ),
                };
                if added.is_err() {
                    return false;
                }
            }
            true
        };
        let config = ServerConfig {
            auth_token: token::of_invocation(INVOCATION).unwrap(),
            ..ServerConfig::default()
        };
        let handler = Handler {
            handle: Some(Arc::new(handler)),
        };
        let run_dir = run_dir.to_str().unwrap();
        let mut server = ManagedServer::new(run_dir, "apps-lookup", config, handler);
        let running = server.running_flag();
        let listening = server.listening_signal();
        let thread = std::thread::spawn(move || {
            let _ = server.run();
        });
        assert!(listening.wait(LONG));
        Self {
            running,
            thread: Some(thread),
            asked,
        }
    }
}

impl Drop for Server {
    fn drop(&mut self) {
        self.running.store(false, Ordering::SeqCst);
        let _ = self.thread.take().unwrap().join();
    }
}

fn lookup(run_dir: &Path) -> Lookup {
    Lookup::start(run_dir.to_str().unwrap(), Some(INVOCATION), 100).unwrap()
}

#[test]
fn the_first_call_gets_an_answer_and_the_next_one_from_memory() {
    let dir = tempfile::tempdir().unwrap();
    let server = Server::start(dir.path());
    let lookup = lookup(dir.path());
    let wanted = [(1, 100), (2, 200), (3, 300), (4, 7), (0, 1), (5, 0)];
    let found = lookup.cgroups(wanted, LONG);
    let mut pids: Vec<_> = found.keys().copied().collect();
    pids.sort_unstable();
    // 4 is another process now
    assert_eq!(pids, [2, 3]);
    assert_eq!(found[&2].status, Status::RetryLater);
    let shop = &found[&3];
    assert_eq!((&*shop.name, &*shop.path), ("shop", "/docker/01"));
    assert_eq!(shop.orchestrator, Orchestrator::Docker);
    assert_eq!(shop.labels, [("team".into(), "blue".into())]);

    let before = server.asked.load(Ordering::Relaxed);
    assert_eq!(lookup.cgroups([(3, 300)], LONG).len(), 1);
    assert_eq!(server.asked.load(Ordering::Relaxed), before);
    let metrics = &lookup.shared.metrics;
    assert_eq!((metrics.sent.get(), metrics.responded.get()), (1, 1));
    assert_eq!(metrics.unknown.get(), 2);
}

/// More processes than are kept, asked for by two calls at a time.
#[test]
fn a_call_gets_all_that_it_wants() {
    let dir = tempfile::tempdir().unwrap();
    let _server = Server::start(dir.path());
    let lookup = lookup(dir.path());
    let wanted = |first: u32| (first..first + 20_000).map(|pid| (pid, u64::from(pid) * 100));
    std::thread::scope(|scope| {
        for first in [3, 10_000] {
            let (lookup, wanted) = (&lookup, &wanted);
            scope.spawn(move || {
                for _ in 0..3 {
                    assert_eq!(lookup.cgroups(wanted(first), LONG).len(), 20_000);
                }
            });
        }
    });
    // afterwards there are no more than were allowed
    let metrics = &lookup.shared.metrics;
    let mut state = lookup.shared.state();
    let kept = (3..30_000).filter(|pid| {
        let id = (*pid, u64::from(*pid) * 100);
        state.cache.get(id, metrics).is_some()
    });
    assert_eq!(kept.count(), 100);
}

#[test]
fn without_the_other_plugin_nobody_waits_long() {
    let dir = tempfile::tempdir().unwrap();
    let lookup = lookup(dir.path());
    let start = Instant::now();
    for _ in 0..2 {
        assert!(lookup.cgroups([(3, 300)], LONG).is_empty());
    }
    drop(lookup);
    assert!(start.elapsed() < LONG);
}
