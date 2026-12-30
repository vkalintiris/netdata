// SPDX-License-Identifier: GPL-3.0-or-later
//! The clean-up that runs beside the writes, in small steps: dimensions without data, charts without dimensions,
//! labels without charts, alert rows of deleted hosts, free pages and the write-ahead log. The times are those of
//! the C daemon.

use crate::{
    store::{DimensionData, DimensionRetention, Error, Store},
    write::delete_dimension,
};
use nd_sqlite::{Conn, Settings, Vacuum, column, rusqlite::params};
use std::{
    ops::ControlFlow,
    time::{Duration, Instant},
};
use uuid::Uuid;

/// The times and limits of the clean-up.
#[derive(Clone, Copy, Debug)]
pub struct Limits {
    /// Between two passes.
    pub pass_every: Duration,
    /// Before the first check of dimensions, charts, labels and alert rows.
    pub first_check_after: Duration,
    /// The longest one slice of a check, or of the clean-up of queued contexts, runs.
    pub slice: Duration,
    /// How many rows a slice takes at a time, before it looks at the clock.
    pub rows_per_step: u32,
    pub dimension_slice_every: Duration,
    /// Between two full checks of the dimensions.
    pub dimensions_again_after: Duration,
    pub chart_slice_every: Duration,
    pub label_slice_every: Duration,
    pub context_first_after: Duration,
    pub context_every: Duration,
    pub alert_orphans_every: Duration,
    /// `[sqlite] journal size limit`: the context clean-up waits while the log is over ten times this.
    pub journal_size_limit: i64,
}

impl Default for Limits {
    fn default() -> Self {
        let seconds = Duration::from_secs;
        Self {
            pass_every: seconds(5),
            first_check_after: seconds(1800),
            slice: seconds(5),
            rows_per_step: 1000,
            dimension_slice_every: seconds(60),
            dimensions_again_after: seconds(7 * 86400),
            chart_slice_every: seconds(60),
            label_slice_every: seconds(3600),
            context_first_after: seconds(5),
            context_every: seconds(300),
            alert_orphans_every: seconds(3600),
            journal_size_limit: Settings::default().journal_size_limit,
        }
    }
}

/// The C daemon removes these when a host is deleted: the rows of health for hosts that `host` no longer has.
const ALERT_ORPHANS: [&str; 4] = [
    "health_log WHERE host_id NOT IN (SELECT host_id FROM host)",
    "health_log_detail WHERE health_log_id NOT IN (SELECT health_log_id FROM health_log)",
    "alert_version WHERE health_log_id NOT IN (SELECT health_log_id FROM health_log)",
    "alert_queue WHERE host_id NOT IN (SELECT host_id FROM host)",
];

/// For so long a statement may keep the others from the database.
const MOMENT: Duration = Duration::from_millis(50);

#[derive(Clone, Copy, Debug)]
enum Table {
    Dimension,
    Chart,
    ChartLabel,
}

impl Table {
    fn name(self) -> &'static str {
        match self {
            Self::Dimension => "dimension",
            Self::Chart => "chart",
            Self::ChartLabel => "chart_label",
        }
    }
}

/// A walk over the rows that a table has when the walk begins, a slice at a time.
struct Sweep {
    table: Table,
    next: Instant,
    /// The last row looked at, and the last row to look at. None between two walks.
    walk: Option<(i64, i64)>,
    /// How many rows the next statement looks at: as many as the disk gives in a moment, as others wait for it.
    rows: u32,
    done: bool,
}

impl Sweep {
    fn new(table: Table, next: Instant) -> Self {
        Self {
            table,
            next,
            walk: None,
            rows: u32::MAX,
            done: false,
        }
    }

    /// Runs a slice when one is due. True when it did not, so that the next sweep may.
    fn step(
        &mut self,
        store: &Store,
        data: &dyn DimensionData,
        limits: &Limits,
        now: Instant,
        stop: &dyn Fn() -> bool,
    ) -> Result<bool, Error> {
        if self.done || self.next > now {
            return Ok(true);
        }
        let name = self.table.name();
        let (mut last, end) = match self.walk {
            Some(walk) => walk,
            None => {
                let sql = format!("SELECT max(rowid) FROM {name}");
                let max = store
                    .meta
                    .lock_last()?
                    .query_first(&sql, [], |row| column::int64(row, 0))?;
                (0, max.unwrap_or(0))
            }
        };

        let started = Instant::now();
        while last < end && started.elapsed() < limits.slice && !stop() {
            let rows = self.rows.min(limits.rows_per_step).max(1);
            let db = store.meta.lock_last()?;
            let begun = Instant::now();
            let sql = format!(
                "SELECT max(rowid) FROM (SELECT rowid FROM {name} WHERE rowid > ?1 AND rowid <= ?2 \
                 ORDER BY rowid LIMIT ?3)"
            );
            let upto = db
                .query_first(&sql, params![last, end, rows], |row| column::int64(row, 0))?
                .filter(|&upto| upto > last)
                .unwrap_or(end);
            let gone = self.clean(&db, data, last, upto)?;
            self.rows = if begun.elapsed() > MOMENT {
                rows / 2
            } else {
                rows.saturating_mul(2)
            };
            drop(db);
            if !store.in_turns(gone, &|| !stop(), |db, id| Ok(delete_dimension(db, id)?))? {
                break;
            }
            last = upto;
        }

        if last < end {
            self.walk = Some((last, end));
        } else {
            tracing::info!("METADATA: the check of table {name} completed");
            self.walk = None;
        }
        let pause = match self.table {
            Table::Dimension if self.walk.is_none() => limits.dimensions_again_after,
            Table::Dimension => limits.dimension_slice_every,
            Table::Chart => limits.chart_slice_every,
            Table::ChartLabel => limits.label_slice_every,
        };
        // charts and labels are checked once in the life of the daemon
        self.done = self.walk.is_none() && !matches!(self.table, Table::Dimension);
        self.next = now + pause;
        Ok(false)
    }

    /// Looks at the rows after `after` up to `upto`, and returns the dimensions to delete.
    fn clean(
        &self,
        db: &Conn,
        data: &dyn DimensionData,
        after: i64,
        upto: i64,
    ) -> Result<Vec<Uuid>, Error> {
        let range = params![after, upto];
        let mut gone = Vec::new();
        match self.table {
            Table::Dimension => {
                db.query(
                    "SELECT dim_id FROM dimension WHERE rowid > ?1 AND rowid <= ?2",
                    range,
                    |row| {
                        gone.extend(
                            column::uuid(row, 0)
                                .filter(|&id| data.retention(id) == DimensionRetention::Gone),
                        );
                        ControlFlow::Continue(())
                    },
                )?;
            }
            Table::Chart => {
                db.execute(
                    "DELETE FROM chart WHERE rowid > ?1 AND rowid <= ?2 AND NOT EXISTS \
                     (SELECT 1 FROM dimension WHERE dimension.chart_id = chart.chart_id)",
                    range,
                )?;
            }
            Table::ChartLabel => {
                db.execute(
                    "DELETE FROM chart_label WHERE rowid > ?1 AND rowid <= ?2 AND NOT EXISTS \
                     (SELECT 1 FROM chart WHERE chart.chart_id = chart_label.chart_id)",
                    range,
                )?;
            }
        }
        Ok(gone)
    }
}

/// The clean-up of the queued contexts of one host, which can take more than one slice.
struct ContextWalk {
    host: Uuid,
    /// The last queue row that the walk covers: what is queued later stays queued.
    last_queued: i64,
    /// The dimensions still to look at.
    dimensions: Vec<Uuid>,
}

/// The state of the clean-up of one run of the daemon.
pub struct Maintenance {
    limits: Limits,
    dimensions: Sweep,
    charts: Sweep,
    labels: Sweep,
    alerts_next: Instant,
    context_next: Instant,
    /// The last host whose queued contexts were checked, while a round over the hosts is under way.
    context_host: Option<Uuid>,
    /// Set while that host is not finished.
    context_walk: Option<ContextWalk>,
    vacuum: Vacuum,
}

impl Maintenance {
    /// `now` is the start of the daemon.
    pub fn new(limits: Limits, now: Instant) -> Self {
        let first = now + limits.first_check_after;
        Self {
            dimensions: Sweep::new(Table::Dimension, first),
            charts: Sweep::new(Table::Chart, first),
            labels: Sweep::new(Table::ChartLabel, first),
            alerts_next: first,
            context_next: now + limits.context_first_after,
            context_host: None,
            context_walk: None,
            vacuum: Vacuum::default(),
            limits,
        }
    }

    pub(crate) fn limits(&self) -> &Limits {
        &self.limits
    }

    /// One pass: what is due at `now`, no part of it for much longer than [`Limits::slice`].
    ///
    /// `stop` is asked between the steps and between the chunks of a step. Once it says yes, the pass returns;
    /// a later one goes on where it stopped.
    pub fn run(
        &mut self,
        store: &Store,
        data: &dyn DimensionData,
        now: Instant,
        stop: &dyn Fn() -> bool,
    ) -> Result<(), Error> {
        self.contexts(store, data, now, stop)?;

        // one check at a time: the next one only while the one before it has nothing to do
        if !stop()
            && self.dimensions.step(store, data, &self.limits, now, stop)?
            && !stop()
            && self.charts.step(store, data, &self.limits, now, stop)?
            && !stop()
        {
            self.labels.step(store, data, &self.limits, now, stop)?;
        }

        if self.alerts_next <= now && !stop() {
            self.alerts_next = now + self.limits.alert_orphans_every;
            // these read whole tables, most often for nothing: that is seen without keeping health waiting
            let reader = store.meta.open_reader().ok();
            for rows in ALERT_ORPHANS {
                if stop() {
                    break;
                }
                let is_there = match &reader {
                    Some(reader) => reader
                        .query_first(&format!("SELECT 1 FROM {rows} LIMIT 1"), [], |_| ())?
                        .is_some(),
                    None => true,
                };
                if is_there {
                    store
                        .meta
                        .lock_last()?
                        .execute(&format!("DELETE FROM {rows}"), [])?;
                }
            }
        }

        if stop() {
            return Ok(());
        }
        self.vacuum.run(&*store.meta.lock_last()?, "METADATA", now);
        store.meta.checkpoint()?;
        Ok(())
    }

    /// The dimensions of queued contexts that have no data, one host at a time. The writer is released between
    /// chunks.
    fn contexts(
        &mut self,
        store: &Store,
        data: &dyn DimensionData,
        now: Instant,
        stop: &dyn Fn() -> bool,
    ) -> Result<(), Error> {
        let limit = self.limits.journal_size_limit;
        if self.context_next > now || stop() || !store.meta.wal_size_acceptable(limit) {
            return Ok(());
        }
        let walk = match self.context_walk.take() {
            Some(walk) => Some(walk),
            None => self.next_context_walk(store)?,
        };
        let Some(mut walk) = walk else {
            self.context_host = None;
            self.context_next = now + self.limits.context_every;
            return Ok(());
        };

        let step = usize::try_from(self.limits.rows_per_step.max(1)).unwrap_or(usize::MAX);
        let started = Instant::now();
        while !walk.dimensions.is_empty() {
            if stop()
                || started.elapsed() >= self.limits.slice
                || !store.meta.wal_size_acceptable(limit)
            {
                self.context_walk = Some(walk);
                return Ok(());
            }
            let some = walk
                .dimensions
                .split_off(walk.dimensions.len().saturating_sub(step));
            // as C: only what the engine says is gone, so nothing without an engine
            store.in_turns(some, &|| true, |db, id| {
                if data.retention(id) == DimensionRetention::Gone {
                    delete_dimension(db, id)?;
                }
                Ok(())
            })?;
        }
        store.meta.lock_last()?.execute(
            "DELETE FROM ctx_metadata_cleanup WHERE host_id = ?1 AND id <= ?2",
            params![walk.host.as_bytes(), walk.last_queued],
        )?;
        Ok(())
    }

    /// The walk over the next host that has queued contexts; None at the end of a round over the hosts.
    fn next_context_walk(&mut self, store: &Store) -> Result<Option<ContextWalk>, Error> {
        // the walk can be long, so health does not wait for it when there is a second connection
        let reader = store.meta.open_reader().ok();
        let writer = match reader {
            Some(_) => None,
            None => Some(store.meta.lock_last()?),
        };
        let Some(db) = reader.as_ref().or(writer.as_deref()) else {
            return Ok(None);
        };
        // blobs sort by their bytes, and every one sorts after the empty one
        let after = self
            .context_host
            .map_or_else(Vec::new, |host| host.as_bytes().to_vec());
        let host = db
            .query_first(
                "SELECT host_id FROM ctx_metadata_cleanup WHERE host_id > ?1 AND length(host_id) = 16 \
                 ORDER BY host_id LIMIT 1",
                [after],
                |row| column::uuid(row, 0),
            )?
            .flatten();
        let Some(host) = host else {
            return Ok(None);
        };
        self.context_host = Some(host);

        let last_queued = db
            .query_first(
                "SELECT max(id) FROM ctx_metadata_cleanup WHERE host_id = ?1",
                [host.as_bytes()],
                |row| column::int64(row, 0),
            )?
            .unwrap_or(0);
        let mut dimensions = Vec::new();
        db.query(
            "SELECT d.dim_id FROM chart c CROSS JOIN dimension d WHERE c.host_id = ?1 AND c.context IN \
             (SELECT context FROM ctx_metadata_cleanup WHERE host_id = ?1) AND d.chart_id = c.chart_id",
            [host.as_bytes()],
            |row| {
                dimensions.extend(column::uuid(row, 0));
                ControlFlow::Continue(())
            },
        )?;
        Ok(Some(ContextWalk {
            host,
            last_queued,
            dimensions,
        }))
    }
}
