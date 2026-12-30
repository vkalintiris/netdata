// SPDX-License-Identifier: GPL-3.0-or-later
//! The charts of the daemon about itself: `nd-pulse`.
//!
//! - Needs: what the other parts count, in [`Sources`]; [`Counters`], where the web server, its queries and Cloud count as it
//!   happens; and the model for the charts.
//! - Runs: a thread, each `[pulse] update every`. It is not a task, as the engine asks the file system for its figures.
//! - Start: [`open`] after the model, the thread last. Stop: [`Step::Workers`], late, so that it sees what the others do.
//!   What it asks then may be stopped, but is still there.
//! - Not with `[plugins] netdata pulse = no`.

mod glibc;

use std::sync::Arc;
use std::time::Duration;

use nd_collect::{Cx, HostSink, Tick};
use nd_config::sections::pulse;
use nd_functions::Functions;
use nd_health::Health;
use nd_model::{Host, Hosts};
use nd_pulse::{Counters, Dbengine, Figures, Memory, Pulse, Queue, Runtime};
use nd_registry::Registry;
use tokio::runtime::Handle;

use self::glibc::Glibc;
use super::alerts::Rules;
use super::cloud::Cloud;
use super::metadata::Metadata;
use super::ml::Ml;
use super::storage;
use super::streaming::Streaming;
use crate::frame::Parts;
use crate::settings::Settings;
use crate::shutdown::Step;
use crate::status::StatusFile;
use crate::sys;

/// Whom the charts are about.
pub struct Sources {
    pub hosts: Arc<Hosts>,
    pub storage: Arc<storage::Joined>,
    pub metadata: Arc<Metadata>,
    pub registry: Arc<Registry>,
    pub functions: Arc<Functions>,
    pub health: Arc<Health>,
    pub rules: Arc<Rules>,
    pub ml: Option<Arc<Ml>>,
    pub streaming: Arc<Streaming>,
    pub cloud: Cloud,
    pub web: Option<nd_http::Load>,
    /// Only when dbengine leaves memory for others.
    pub memory: Option<Arc<StatusFile>>,
    pub runtime: Handle,
}

fn count(value: usize) -> Option<u64> {
    u64::try_from(value).ok()
}

impl Sources {
    fn queues(&self) -> Vec<Queue> {
        let mut queues = vec![
            Queue {
                name: "metadata",
                depth: count(self.metadata.waiting()),
                dropped: None,
            },
            Queue {
                name: "functions",
                depth: count(self.functions.running()),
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
        let sender = self.streaming.sender()?;
        let hosts = self.hosts.all();
        let waiting = hosts.iter().filter_map(|host| sender.status(host));
        count(waiting.map(|status| status.buffer.0).sum())
    }

    fn figures(&self) -> Figures {
        let (logs, shown) = self.health.memory();
        let engine = self.storage.engine.as_ref();
        let line = &self.cloud.line;
        Figures {
            health_queries: self.rules.figures().queries,
            cloud: line.online().then(|| nd_pulse::Cloud {
                stats: line.stats(),
            }),
            memory: Memory {
                ml: self.ml.as_ref().map(|ml| ml.bytes()),
                health: count(logs + shown),
                sqlite3: Some(sys::sqlite_memory()),
                streaming: self.send_buffers(),
                // the samples are in the engine, and the model is not counted
                rrd: None,
            },
            memory_available: self
                .memory
                .as_ref()
                .and_then(|status| status.available_memory()),
            dbengine: engine.map(|engine| Dbengine {
                engine: engine.statistics(),
            }),
            sqlite: Some(self.metadata.statistics()),
            registry: self.registry.statistics(),
            ml: self.ml.as_ref().and_then(|ml| ml.figures()),
            runtimes: vec![Runtime::of("daemon", &self.runtime)],
            queues: self.queues(),
            ..Figures::default()
        }
    }
}

/// The uptime counts from here.
pub fn open(settings: &Settings, hosts: &Arc<Hosts>, counters: &Arc<Counters>) -> Pulse {
    Pulse::new(hosts.clone(), settings.extended_pulse, counters.clone())
}

pub fn start(
    parts: &mut Parts,
    settings: &Settings,
    mut pulse: Pulse,
    localhost: &Arc<Host>,
    sources: Sources,
) {
    if !settings.plugins.pulse {
        return;
    }
    let of_host = localhost.info().update_every;
    let every = pulse::update_every(&settings.config, of_host.into());
    let every = u32::try_from(every).unwrap_or(of_host).max(1);
    let sink = HostSink::new(localhost.clone());
    let counters: Arc<Counters> = pulse.counters().clone();
    let mut glibc = settings
        .extended_pulse
        .then(|| Glibc::new(&settings.config, every));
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
            pulse.collect(&cx, &sources.figures(), Some(&*sources.streaming));
            if let Some(glibc) = &mut glibc {
                glibc.collect(&sink, tick.uptime);
            }
        },
    );
}
