// SPDX-License-Identifier: GPL-3.0-or-later
//! What the daemon counts as it happens. Every method is a few atomic operations.

use std::{
    sync::atomic::{AtomicI64, AtomicU64, Ordering::Relaxed},
    time::Duration,
};

/// Who asked the query engine.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum QuerySource {
    Data,
    Weights,
    Badge,
    Health,
    Ml,
    Exporters,
    Backfill,
    Replication,
}

pub(crate) const SOURCES: usize = 8;

#[derive(Debug, Default)]
pub(crate) struct Query {
    pub queries: AtomicU64,
    pub points_read: AtomicU64,
    pub points_generated: AtomicU64,
}

/// The smallest, sum and largest of durations since the last [`take`](Spread::take).
#[derive(Debug)]
pub(crate) struct Spread {
    count: AtomicU64,
    sum: AtomicU64,
    min: AtomicU64,
    max: AtomicU64,
}

impl Default for Spread {
    fn default() -> Self {
        Self {
            count: AtomicU64::new(0),
            sum: AtomicU64::new(0),
            min: AtomicU64::new(u64::MAX),
            max: AtomicU64::new(0),
        }
    }
}

/// In microseconds; all zero without samples.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct Taken {
    pub average: u64,
    pub min: u64,
    pub max: u64,
}

impl Spread {
    fn add(&self, value: Duration) {
        let us = micros(value);
        self.sum.fetch_add(us, Relaxed);
        self.min.fetch_min(us, Relaxed);
        self.max.fetch_max(us, Relaxed);
        self.count.fetch_add(1, Relaxed);
    }
    pub fn take(&self) -> Taken {
        let count = self.count.swap(0, Relaxed);
        let sum = self.sum.swap(0, Relaxed);
        let min = self.min.swap(u64::MAX, Relaxed);
        let max = self.max.swap(0, Relaxed);
        Taken {
            average: sum.checked_div(count).unwrap_or(0),
            min: if min == u64::MAX { 0 } else { min },
            max,
        }
    }
}

fn micros(duration: Duration) -> u64 {
    u64::try_from(duration.as_micros()).unwrap_or(u64::MAX)
}

#[derive(Debug, Default)]
pub struct Counters {
    pub(crate) clients: AtomicI64,
    pub(crate) requests: AtomicU64,
    pub(crate) request_us: AtomicU64,
    pub(crate) request_max_us: AtomicU64,
    pub(crate) content: AtomicU64,
    pub(crate) compressed: AtomicU64,
    pub(crate) received: AtomicU64,
    pub(crate) sent: AtomicU64,
    pub(crate) queries: [Query; SOURCES],
    pub(crate) acks: Spread,
    pub(crate) jitter: Spread,
}

impl Counters {
    /// A client of the web server connected.
    pub fn client_connected(&self) {
        self.clients.fetch_add(1, Relaxed);
    }
    pub fn client_disconnected(&self) {
        self.clients.fetch_sub(1, Relaxed);
    }
    /// A request was answered in `took`. `content` is the size of the body, `compressed` what it was after compression,
    /// which is the same without it (`nd_http::Completed`: `size`, `sent`).
    pub fn request_completed(&self, took: Duration, content: usize, compressed: usize) {
        let us = micros(took);
        self.requests.fetch_add(1, Relaxed);
        self.request_us.fetch_add(us, Relaxed);
        self.request_max_us.fetch_max(us, Relaxed);
        self.content.fetch_add(content as u64, Relaxed);
        self.compressed.fetch_add(compressed as u64, Relaxed);
    }
    /// Bytes of the web server on the wire.
    pub fn web_bytes(&self, received: usize, sent: usize) {
        self.received.fetch_add(received as u64, Relaxed);
        self.sent.fetch_add(sent as u64, Relaxed);
    }
    /// `queries` metrics were queried, which read and made these many points.
    pub fn queries(&self, source: QuerySource, queries: u64, read: u64, generated: u64) {
        if let Some(query) = self.queries.get(source as usize) {
            query.queries.fetch_add(queries, Relaxed);
            query.points_read.fetch_add(read, Relaxed);
            query.points_generated.fetch_add(generated, Relaxed);
        }
    }
    /// Netdata Cloud acknowledged a message after this long.
    pub fn cloud_acknowledged(&self, after: Duration) {
        if !after.is_zero() {
            self.acks.add(after);
        }
    }
    /// A loop that ticks woke up this much later than it wanted.
    pub fn woke_late(&self, late: Duration) {
        self.jitter.add(late);
    }
}
