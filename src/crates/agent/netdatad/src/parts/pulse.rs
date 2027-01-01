// SPDX-License-Identifier: GPL-3.0-or-later
//! The charts of the daemon about itself: `nd-pulse`.
//!
//! - Needs: what the other parts count, for which it keeps the whole [`Agent`]; [`Counters`], where the web server, its
//!   queries and Cloud count as it happens; and the model for the charts.
//! - Runs: a thread, each `[pulse] update every`. It is not a task, as the engine asks the file system for its figures.
//! - Start: [`open`] after the model, the thread last. Stop: [`Step::Workers`], late, so that it sees what the others do.
//!   What it asks then may be stopped, but is still there.
//! - Not with `[plugins] netdata pulse = no`.

mod glibc;

use std::sync::Arc;
use std::time::Duration;

use nd_collect::{Cx, HostSink, Tick};
use nd_http::Load;
use nd_pulse::{Counters, Dbengine, Figures, Memory, Pulse, Queried, QuerySource, Queue, Runtime};
use nd_statsd::Statsd;
use parking_lot::Mutex;
use tokio::runtime::Handle;

use self::glibc::Glibc;
use super::web::Bound;
use crate::boot::Agent;
use crate::frame::Parts;
use crate::settings::{self, pulse};
use crate::shutdown::Step;

/// Whom the charts are about: everybody.
struct Sources {
    agent: Arc<Agent>,
    web: Option<Load>,
    statsd: Option<Arc<Mutex<Statsd>>>,
    runtime: Handle,
}

/// What waits for [`start`].
pub struct Ready {
    pulse: Pulse,
    web: Option<Load>,
}

fn count(value: usize) -> Option<u64> {
    u64::try_from(value).ok()
}

impl Sources {
    fn queried(&self) -> Vec<(QuerySource, Queried)> {
        let read_only = |(queries, points_read)| Queried {
            queries,
            points_read,
            points_generated: 0,
        };
        let sent = self.agent.streaming.sender().counters();
        let mut queried = vec![
            (QuerySource::Exporters, read_only(nd_exporting::queried())),
            (
                QuerySource::Replication,
                Queried {
                    queries: sent.replication_queries,
                    points_read: sent.replication_points_read,
                    points_generated: sent.replication_points_generated,
                },
            ),
        ];
        if let Some(ml) = &self.agent.ml {
            queried.push((QuerySource::Ml, read_only(ml.queried())));
        }
        queried
    }

    fn queues(&self) -> Vec<Queue> {
        let mut queues = vec![
            Queue {
                name: "metadata",
                depth: count(self.agent.metadata.waiting()),
                dropped: None,
            },
            Queue {
                name: "functions",
                depth: count(self.agent.functions.calls.running()),
                dropped: None,
            },
        ];
        if let Some(web) = &self.web {
            let load = web.figures();
            queues.push(Queue {
                name: "web",
                depth: count(load.waiting),
                dropped: Some(load.refused),
            });
        }
        queues
    }

    /// Bytes that wait to be sent to a parent, over all hosts.
    fn send_buffers(&self) -> Option<u64> {
        let sender = self.agent.streaming.sender();
        let hosts = self.agent.hosts.all();
        let waiting = hosts.iter().filter_map(|host| sender.status(host));
        count(waiting.map(|status| status.buffer.0).sum())
    }

    fn figures(&self) -> Figures {
        let agent = &*self.agent;
        let (logs, shown) = agent.health.memory();
        let engine = agent.storage.engine.as_ref();
        let line = &agent.cloud.line;
        Figures {
            health_queries: agent.rules.figures().queries,
            queried: self.queried(),
            statsd_bytes: self.statsd.as_ref().and_then(|s| s.lock().traffic()),
            cloud: line.online().then(|| nd_pulse::Cloud {
                stats: line.stats(),
            }),
            memory: Memory {
                ml: agent.ml.as_ref().map(|ml| ml.bytes()),
                health: count(logs + shown),
                sqlite3: Some(nd_sqlite::memory_used()),
                streaming: self.send_buffers(),
                // the samples are in the engine, and the model is not counted
                rrd: None,
            },
            // only when dbengine leaves memory for others
            memory_available: (agent.storage.leaves_memory)
                .then(|| agent.status.available_memory())
                .flatten(),
            dbengine: engine.map(|engine| Dbengine {
                engine: engine.statistics(),
            }),
            sqlite: Some(agent.metadata.statistics()),
            registry: agent.registry.statistics(),
            ml: agent.ml.as_ref().and_then(|ml| ml.figures()),
            runtimes: vec![Runtime::of("daemon", &self.runtime)],
            queues: self.queues(),
            ..Figures::default()
        }
    }
}

/// The uptime counts from here.
pub fn open(agent: &Agent, web: &Bound) -> Ready {
    let counters = web.front().counters().clone();
    Ready {
        pulse: Pulse::new(agent.hosts.clone(), agent.settings.extended_pulse, counters),
        web: web.load(),
    }
}

pub fn start(
    parts: &mut Parts,
    agent: &Arc<Agent>,
    ready: Ready,
    statsd: Option<Arc<Mutex<Statsd>>>,
) {
    let (settings, localhost) = (&agent.settings, &agent.localhost);
    let Ready { mut pulse, web } = ready;
    let sources = Sources {
        agent: agent.clone(),
        web,
        statsd,
        runtime: Handle::current(),
    };
    if !settings.plugins.pulse {
        return;
    }
    let of_host = localhost.info().update_every;
    let every = pulse::update_every(&settings.config, of_host.into());
    let every = u32::try_from(every).unwrap_or(of_host).max(1);
    let sink = HostSink::new(localhost.clone());
    let counters: Arc<Counters> = pulse.counters().clone();
    // without such an allocator its option would mean nothing
    let mut glibc = (settings.extended_pulse && nd_sys::allocator().is_some())
        .then(|| Glibc::new(settings::pulse::glibc_every(&settings.config, every)));
    let mut last: Option<Duration> = None;
    parts.ticking(
        Step::Workers,
        "pulse",
        "PULSE",
        Duration::from_secs(every.into()),
        move |late| {
            counters.woke_late(late);
            let tick = Tick::read(every);
            let before = last.replace(tick.uptime).unwrap_or(tick.uptime);
            let cx = Cx {
                sink: &sink,
                tick: Tick {
                    elapsed: tick.uptime.saturating_sub(before),
                    ..tick
                },
            };
            pulse.collect(&cx, &sources.figures(), Some(&*sources.agent.streaming));
            if let Some(glibc) = &mut glibc {
                glibc.collect(&sink, tick.uptime);
            }
        },
    );
}
