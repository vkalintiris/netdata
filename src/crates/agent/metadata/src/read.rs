// SPDX-License-Identifier: GPL-3.0-or-later
//! What is loaded from the databases. Rows are handed over one at a time: a parent has very many.
//!
//! A row whose ids are not UUIDs is skipped, as C skips it. Each `for_each_*` stops early when its callback
//! returns [`ControlFlow::Break`]. An error may come after some rows were delivered.

use crate::{
    rows::{AgentEvent, ArchivedHost, ChartSummary, Context, DimensionSummary, Host, Label},
    store::Error,
    write::LABEL_SOURCE_MASK,
};
use nd_base::{Algorithm, ChartType, DbMode, Seconds};
use nd_sqlite::{
    Conn, column,
    rusqlite::{Row, params},
};
use std::ops::ControlFlow;
use uuid::Uuid;

/// Which stored hosts are worth loading.
#[derive(Clone, Copy, Debug)]
pub struct LoadPolicy {
    pub now: Seconds,
    /// `[db] cleanup ephemeral hosts after`, 0 for never.
    pub cleanup_ephemeral_after: Seconds,
}

/// How a load of hosts went.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Loaded {
    pub hosts: usize,
    /// Ephemeral hosts that Cloud does not know and that were unregistered or are gone too long.
    pub skipped: usize,
}

/// Read-only connections to the two databases, for one thread.
pub struct Reader {
    meta: Conn,
    /// `None`: the contexts are in memory, so none are stored.
    context: Option<Conn>,
}

fn text(row: &Row<'_>, at: usize) -> String {
    column::text(row, at).unwrap_or_default()
}

fn algorithm(number: i64) -> Algorithm {
    match number {
        1 => Algorithm::Incremental,
        2 => Algorithm::PercentOfIncrementalRow,
        3 => Algorithm::PercentOfAbsoluteRow,
        _ => Algorithm::Absolute,
    }
}

fn chart_type(number: i64) -> ChartType {
    match number {
        1 => ChartType::Area,
        2 => ChartType::Stacked,
        3 => ChartType::Heatmap,
        _ => ChartType::Line,
    }
}

fn labels(db: &Conn, sql: &str, owner: Uuid) -> Result<Vec<Label>, Error> {
    let mut labels = Vec::new();
    db.query(sql, [owner.as_bytes()], |row| {
        if let (Some(name), Some(value)) = (column::text(row, 0), column::text(row, 1)) {
            labels.push(Label {
                name,
                value,
                source: column::int(row, 2) as u32 & LABEL_SOURCE_MASK,
            });
        }
        ControlFlow::Continue(())
    })?;
    Ok(labels)
}

/// Runs a query whose callback can fail, and gives that failure back.
fn each(
    db: &Conn,
    sql: &str,
    params: impl nd_sqlite::rusqlite::Params,
    mut row: impl FnMut(&Row<'_>) -> Result<ControlFlow<()>, Error>,
) -> Result<(), Error> {
    let mut failed = None;
    db.query(sql, params, |found| {
        row(found).unwrap_or_else(|error| {
            failed = Some(error);
            ControlFlow::Break(())
        })
    })?;
    failed.map_or(Ok(()), Err)
}

impl Reader {
    pub(crate) fn new(meta: Conn, context: Option<Conn>) -> Self {
        Self { meta, context }
    }

    /// Every stored host that is a child or a virtual node, with its system information, labels and node id.
    pub fn for_each_archived_host(
        &self,
        policy: LoadPolicy,
        mut host: impl FnMut(ArchivedHost) -> ControlFlow<()>,
    ) -> Result<Loaded, Error> {
        let mut loaded = Loaded::default();
        let sql = "SELECT h.host_id, h.hostname, h.registry_hostname, h.update_every, h.os, h.timezone, h.hops, \
                   h.memory_mode, h.abbrev_timezone, h.utc_offset, h.program_name, h.program_version, h.entries, \
                   h.health_enabled, h.last_connected, hl.label_value = 'true', ni.node_id IS NOT NULL, ni.node_id \
                   FROM host h \
                   LEFT JOIN host_label hl ON hl.host_id = h.host_id AND hl.label_key = '_is_ephemeral' \
                   LEFT JOIN node_instance ni ON ni.host_id = h.host_id \
                   WHERE h.hops > 0";
        each(&self.meta, sql, [], |row| {
            let Some(id) = column::uuid(row, 0) else {
                tracing::error!("Skipping a stored host whose host_id is not a UUID");
                return Ok(ControlFlow::Continue(()));
            };
            let last_connected = match column::int64(row, 14) {
                0 => policy.now,
                at => at,
            };
            let ephemeral = column::int(row, 15) != 0;
            let registered = column::int(row, 16) != 0;
            let expired = policy.cleanup_ephemeral_after > 0
                && policy.now.saturating_sub(last_connected) > policy.cleanup_ephemeral_after;
            if ephemeral && !registered && (last_connected == 1 || expired) {
                tracing::info!(
                    "Skipping unregistered ephemeral host \"{}\" with GUID \"{id}\"",
                    text(row, 1)
                );
                loaded.skipped += 1;
                return Ok(ControlFlow::Continue(()));
            }

            let stored = Host {
                id,
                hostname: text(row, 1),
                registry_hostname: text(row, 2),
                update_every: column::int(row, 3).max(1),
                os: text(row, 4),
                timezone: text(row, 5),
                hops: column::int(row, 6),
                memory_mode: match column::int64(row, 7) {
                    0 => DbMode::None,
                    4 => DbMode::Alloc,
                    5 => DbMode::DbEngine,
                    _ => DbMode::Ram,
                },
                abbrev_timezone: text(row, 8),
                utc_offset: column::int(row, 9),
                program_name: column::text(row, 10).unwrap_or_else(|| "unknown".into()),
                program_version: column::text(row, 11).unwrap_or_else(|| "unknown".into()),
                history_entries: column::int64(row, 12),
                health_enabled: column::int(row, 13) != 0,
                last_connected,
            };
            loaded.hosts += 1;
            Ok(host(ArchivedHost {
                system_info: self.system_info(id)?,
                labels: self.host_labels(id)?,
                node_id: column::uuid(row, 17),
                ephemeral,
                host: stored,
            }))
        })?;
        Ok(loaded)
    }

    pub(crate) fn system_info(&self, host: Uuid) -> Result<Vec<(String, String)>, Error> {
        let mut values = Vec::new();
        self.meta.query(
            "SELECT system_key, system_value FROM host_info WHERE host_id = ?1",
            [host.as_bytes()],
            |row| {
                if let (Some(key), Some(value)) = (column::text(row, 0), column::text(row, 1)) {
                    values.push((key, value));
                }
                ControlFlow::Continue(())
            },
        )?;
        Ok(values)
    }

    pub(crate) fn host_labels(&self, host: Uuid) -> Result<Vec<Label>, Error> {
        let sql = "SELECT label_key, label_value, source_type FROM host_label WHERE host_id = ?1";
        labels(&self.meta, sql, host)
    }

    pub fn chart_labels(&self, chart: Uuid) -> Result<Vec<Label>, Error> {
        let sql = "SELECT label_key, label_value, source_type FROM chart_label WHERE chart_id = ?1";
        labels(&self.meta, sql, chart)
    }

    fn instance_uuid(&self, column_name: &str, host: Uuid) -> Result<Option<Uuid>, Error> {
        let sql = format!("SELECT {column_name} FROM node_instance WHERE host_id = ?1");
        let found = self
            .meta
            .query_first(&sql, [host.as_bytes()], |row| column::uuid(row, 0))?;
        Ok(found.flatten())
    }

    pub fn node_id(&self, host: Uuid) -> Result<Option<Uuid>, Error> {
        self.instance_uuid("node_id", host)
    }

    pub fn claim_id(&self, host: Uuid) -> Result<Option<Uuid>, Error> {
        self.instance_uuid("claim_id", host)
    }

    /// The node ids of all stored hosts that have one, with this machine.
    pub fn for_each_node_id(
        &self,
        mut node: impl FnMut(Uuid, Uuid) -> ControlFlow<()>,
    ) -> Result<(), Error> {
        self.meta.query(
            "SELECT ni.host_id, ni.node_id FROM host h, node_instance ni \
             WHERE h.host_id = ni.host_id AND ni.node_id IS NOT NULL",
            [],
            |row| match (column::uuid(row, 0), column::uuid(row, 1)) {
                (Some(host), Some(id)) => node(host, id),
                _ => ControlFlow::Continue(()),
            },
        )?;
        Ok(())
    }

    /// The hosts of this hostname, or all of them: for `netdatacli remove-stale-node`.
    pub fn host_ids(&self, hostname: Option<&str>) -> Result<Vec<Uuid>, Error> {
        let mut ids = Vec::new();
        self.meta.query(
            "SELECT host_id FROM host WHERE ?1 IS NULL OR hostname = ?1",
            params![hostname],
            |row| {
                ids.extend(column::uuid(row, 0));
                ControlFlow::Continue(())
            },
        )?;
        Ok(ids)
    }

    /// The stored contexts of a host, those of version 0 and the deleted ones too.
    pub fn for_each_context(
        &self,
        host: Uuid,
        mut context: impl FnMut(Context) -> ControlFlow<()>,
    ) -> Result<(), Error> {
        let Some(db) = &self.context else {
            return Ok(());
        };
        db.query(
            "SELECT id, version, title, chart_type, unit, priority, first_time_t, last_time_t, deleted, family \
             FROM context WHERE host_id = ?1",
            [host.as_bytes()],
            |row| {
                context(Context {
                    id: text(row, 0),
                    version: column::int64(row, 1) as u64,
                    title: text(row, 2),
                    chart_type: ChartType::from_name(&text(row, 3)),
                    units: text(row, 4),
                    priority: column::int64(row, 5) as u64,
                    first_time: column::int64(row, 6),
                    last_time: column::int64(row, 7),
                    deleted: column::int(row, 8) != 0,
                    family: column::text(row, 9),
                })
            },
        )?;
        Ok(())
    }

    /// The stored charts of a host.
    pub fn for_each_chart(
        &self,
        host: Uuid,
        mut chart: impl FnMut(ChartSummary) -> ControlFlow<()>,
    ) -> Result<(), Error> {
        self.meta.query(
            "SELECT chart_id, type || '.' || id, name, context, title, unit, priority, update_every, \
             chart_type, family FROM chart WHERE host_id = ?1",
            [host.as_bytes()],
            |row| {
                let Some(id) = column::uuid(row, 0) else {
                    return ControlFlow::Continue(());
                };
                chart(ChartSummary {
                    id,
                    chart_id: text(row, 1),
                    name: column::text(row, 2),
                    context: text(row, 3),
                    title: text(row, 4),
                    units: text(row, 5),
                    priority: column::int64(row, 6),
                    update_every: column::int(row, 7),
                    chart_type: chart_type(column::int64(row, 8)),
                    family: text(row, 9),
                })
            },
        )?;
        Ok(())
    }

    /// The stored dimensions of a host, chart by chart, each chart's in the order they were created.
    pub fn for_each_dimension(
        &self,
        host: Uuid,
        mut dimension: impl FnMut(DimensionSummary) -> ControlFlow<()>,
    ) -> Result<(), Error> {
        // CROSS JOIN keeps chart outside, so that the indexes give the order and nothing is sorted in memory
        self.meta.query(
            "SELECT d.dim_id, c.chart_id, c.type || '.' || c.id, c.context, d.id, d.name, \
             instr(d.options, 'hidden') > 0, d.algorithm, d.rowid \
             FROM chart c CROSS JOIN dimension d WHERE c.host_id = ?1 AND d.chart_id = c.chart_id \
             ORDER BY c.rowid, d.rowid",
            [host.as_bytes()],
            |row| {
                let (Some(id), Some(chart)) = (column::uuid(row, 0), column::uuid(row, 1)) else {
                    return ControlFlow::Continue(());
                };
                dimension(DimensionSummary {
                    id,
                    chart,
                    chart_id: text(row, 2),
                    context: text(row, 3),
                    dimension_id: text(row, 4),
                    name: text(row, 5),
                    hidden: column::int(row, 6) != 0,
                    algorithm: algorithm(column::int64(row, 7)),
                    rowid: column::int64(row, 8),
                })
            },
        )?;
        Ok(())
    }

    /// The id of every stored dimension, of all hosts.
    pub fn for_each_dimension_id(
        &self,
        mut dimension: impl FnMut(Uuid) -> ControlFlow<()>,
    ) -> Result<(), Error> {
        self.meta.query("SELECT dim_id FROM dimension", [], |row| {
            column::uuid(row, 0).map_or(ControlFlow::Continue(()), &mut dimension)
        })?;
        Ok(())
    }

    /// The median of the stored events of a kind, in microseconds; None without events.
    pub fn agent_event_median(&self, kind: AgentEvent) -> Result<Option<i64>, Error> {
        let found = self.meta.query_first(
            "SELECT AVG(value) FROM (SELECT value FROM agent_event_log WHERE event_type = ?1 ORDER BY value \
             LIMIT 2 - (SELECT COUNT(*) FROM agent_event_log WHERE event_type = ?1) % 2 \
             OFFSET (SELECT (COUNT(*) - 1) / 2 FROM agent_event_log WHERE event_type = ?1))",
            [kind as i32],
            |row| {
                let median = column::int64(row, 0);
                (median != 0).then_some(median)
            },
        )?;
        Ok(found.flatten())
    }
}
