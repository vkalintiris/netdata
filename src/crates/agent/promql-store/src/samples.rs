// SPDX-License-Identifier: GPL-3.0-or-later
//! The storage engine of all hosts, as `nd_agent_series_open` of `src/database/engine/demand-rust.c` in C: the tiers of
//! `nd-dbengine`, with the ring of `nd-memdb` in place of tier 0 for the hosts that keep their finest samples in memory.

use std::{any::Any, sync::Arc};

use nd_base::DbMode;
use nd_dbengine::{Engine, engine as db};
use nd_memdb::MemTier;
use nd_model::{Host, Hosts};
use nd_promql::{
    stop::Stop,
    storage::{PageStore, ReadError, SpanRequest},
};
use uuid::Uuid;

use crate::{
    catalogue::host_by_guid,
    reader::{StoredOne, read_error},
};

/// The stored samples of the daemon.
#[derive(Clone)]
pub struct Samples {
    hosts: Arc<Hosts>,
    engine: Option<Arc<Engine>>,
}

impl Samples {
    /// Without an engine only the hosts that keep their samples in memory have any.
    pub fn new(hosts: Arc<Hosts>, engine: impl Into<Option<Arc<Engine>>>) -> Self {
        Self {
            hosts,
            engine: engine.into(),
        }
    }
}

/// A copy of the ring of a metric. A ring without the metric covers no second, so that an older tier 0 on disk, of a
/// time when the host was in another mode, is not read.
fn memory(host: &Host, uuid: &Uuid, request: &SpanRequest) -> db::MemorySamples {
    let nothing = || db::MemorySamples::presence(0, 0, 1);
    let Some(ring) = host.tiers.first().and_then(|tier| {
        let tier: &dyn Any = &*tier.engine;
        tier.downcast_ref::<MemTier>()
    }) else {
        return nothing();
    };
    let Some(about) = ring.copy_ring(uuid, request.first, request.last, false) else {
        return nothing();
    };
    let presence = |stored: nd_storage::Retention| {
        db::MemorySamples::presence(stored.first, stored.last, about.update_every)
    };
    if request.only_presence || request.tier.is_some_and(|tier| tier != 0) {
        return presence(about.stored);
    }
    // One sample more on each side, when the request cuts an interval: the copy then covers all of the request that the
    // ring covers, and no coarser tier takes over a part of a second.
    let slack = i64::from(about.update_every) - 1;
    let first = request.first - slack;
    let last = request.last.saturating_add(slack);
    let Some(copy) = ring.copy_ring(uuid, first, last, true) else {
        return nothing();
    };
    let counter = copy.counter.then_some(copy.total);
    db::MemorySamples::new(copy.first, copy.update_every, &copy.samples, counter)
        .unwrap_or_else(|| presence(copy.stored))
}

impl PageStore for Samples {
    type Series = StoredOne;

    fn group(&self) -> db::ReadGroup {
        db::ReadGroup::new()
    }

    fn open(
        &self,
        host: &[u8],
        uuid: &Uuid,
        request: &SpanRequest,
        stop: &Stop<'_>,
    ) -> Result<Option<StoredOne>, ReadError> {
        let Some(host) = host_by_guid(&self.hosts, host) else {
            return Ok(None);
        };
        let finest = match host.mode {
            DbMode::DbEngine => None,
            DbMode::Ram | DbMode::Alloc => Some(memory(&host, uuid, request)),
            DbMode::None => return Ok(None),
        };
        let asked = db::SeriesRequest {
            first: request.first,
            last: request.last,
            counter: request.counter,
            tier: request.tier.map(|tier| tier as usize),
            resolution: (request.max_cadence > 0).then_some(db::Resolution {
                max_cadence: request.max_cadence,
                needed: request.last_evaluation,
                fine_tail: request.fine_tail,
            }),
        };
        let cancelled = || stop.check().is_err();
        let series = match (&self.engine, finest) {
            (Some(engine), finest) => engine.series(uuid, &asked, finest, &cancelled),
            (None, Some(samples)) => db::Series::of_memory(samples, &asked, &cancelled),
            (None, None) => return Ok(None),
        };
        Ok(series.map_err(read_error)?.map(StoredOne::new))
    }
}
