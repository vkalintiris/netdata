// SPDX-License-Identifier: GPL-3.0-or-later
//! What the daemon fills before each call of [`Pulse::collect`](crate::Pulse::collect). Totals are since the start.

use std::sync::Arc;

use nd_dbengine::engine::EngineStatistics;

use crate::QuerySource;

/// What is left at its default is not charted, or is zero where the chart is there anyway.
#[derive(Default)]
pub struct Figures {
    /// Runs of queries for alerts, when they are not counted with [`Counters::queries`](crate::Counters::queries):
    /// `nd_alerts::Figures::queries`.
    pub health_queries: u64,
    /// What those that count their own queries did, added to [`Counters::queries`](crate::Counters::queries).
    pub queried: Vec<(QuerySource, Queried)>,
    /// Bytes that StatsD received and sent.
    pub statsd_bytes: Option<(u64, u64)>,
    /// None while there is no connection to Netdata Cloud.
    pub cloud: Option<Cloud>,
    pub memory: Memory,
    /// Memory that the machine can still give, only with `dbengine out of memory protection`.
    pub memory_available: Option<u64>,
    pub dbengine: Option<Dbengine>,
    /// `nd_sqlite::Counters::snapshot` of the metadata database.
    pub sqlite: Option<nd_sqlite::CountersSnapshot>,
    /// `nd_registry::Registry::statistics`.
    pub registry: Option<nd_registry::Statistics>,
    /// Only with `[ml] enable statistics charts`; charted with `[pulse] extended`.
    pub ml: Option<Ml>,
    pub runtimes: Vec<Runtime>,
    pub queues: Vec<Queue>,
    pub failures: Failures,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Queried {
    pub queries: u64,
    pub points_read: u64,
    pub points_generated: u64,
}

#[derive(Clone, Copy, Debug, Default)]
pub struct Cloud {
    /// `nd_cloud::Cloud::stats`.
    pub stats: nd_mqtt::Stats,
}

/// Bytes of memory by who holds them. What is not told is part of `other`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Memory {
    /// Samples in the memory database, and the data model.
    pub rrd: Option<u64>,
    pub sqlite3: Option<u64>,
    pub ml: Option<u64>,
    pub health: Option<u64>,
    pub streaming: Option<u64>,
}

#[derive(Clone, Debug, Default)]
pub struct Dbengine {
    /// `nd_dbengine::Engine::statistics`.
    pub engine: EngineStatistics,
}

#[derive(Clone)]
pub struct Ml {
    /// `nd_ml::Trainer::counters`.
    pub counters: Arc<nd_ml::Counters>,
    /// Bytes of ML state of all hosts.
    pub bytes: u64,
}

/// One runtime of tokio.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Runtime {
    /// The value of the label `runtime`.
    pub name: &'static str,
    pub workers: u32,
    pub alive_tasks: u64,
    pub queued_tasks: u64,
    /// Of all workers, since the start.
    pub busy_us: u64,
}

impl Runtime {
    pub fn of(name: &'static str, handle: &tokio::runtime::Handle) -> Self {
        let metrics = handle.metrics();
        let workers = metrics.num_workers();
        let busy_us = (0..workers)
            .map(|worker| metrics.worker_total_busy_duration(worker).as_micros())
            .sum::<u128>();
        Self {
            name,
            workers: u32::try_from(workers).unwrap_or(u32::MAX),
            alive_tasks: metrics.num_alive_tasks() as u64,
            queued_tasks: metrics.global_queue_depth() as u64,
            busy_us: u64::try_from(busy_us).unwrap_or(u64::MAX),
        }
    }
}

/// Work that waits.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Queue {
    /// The value of the label `queue`.
    pub name: &'static str,
    /// What waits now.
    pub depth: Option<u64>,
    /// What was given up because of it, since the start.
    pub dropped: Option<u64>,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Failures {
    /// Panics that were caught or ended a thread or a task.
    pub panics: u64,
    /// Parts, plugins and tasks that were started again after a failure.
    pub restarts: u64,
}
