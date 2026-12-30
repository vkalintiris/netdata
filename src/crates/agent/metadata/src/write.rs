// SPDX-License-Identifier: GPL-3.0-or-later
//! Every change of the two databases that the daemon asks for.

use crate::{
    rows::{AgentEvent, Chart, Context, Dimension, Host, Label},
    store::{DimensionData, DimensionRetention, Error},
};
use nd_sqlite::{Conn, rusqlite, rusqlite::params};
use uuid::Uuid;

/// The bits of a label source that the database keeps; the others are marks of a running daemon.
pub(crate) const LABEL_SOURCE_MASK: u32 = (1 << 29) - 1;

/// One change.
///
/// # Trying again
///
/// A batch that was not stored, or only its beginning, can be applied again as long as nothing was stored after it; an
/// [`Write::AgentEvent`] may then be there twice. When later batches may be stored already, only
/// [`Write::ScheduleContextCleanup`] and [`Write::PruneAgentEvents`] are safe to send again. Every other write sets or
/// removes a state and could undo a newer one: make it again from what the daemon holds now.
///
/// # What comes first
///
/// The samples of a dimension are found again only by its row and that of its chart and host. These writes, and those
/// that change the same rows, overtake all others in the [`Writer`](crate::Writer) when they are in a batch of their own.
/// Among themselves they keep the order, but for a batch that only describes hosts: it goes before the charts and
/// dimensions that wait, as a host without its row is not loaded at all.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Write {
    Host(Box<Host>),
    /// The system information under its environment names. An absent value is stored as `unknown`.
    SystemInfo {
        host: Uuid,
        values: Vec<(String, Option<String>)>,
    },
    /// All labels of the host: those that are not given are removed.
    HostLabels {
        host: Uuid,
        labels: Vec<Label>,
    },
    /// One label of a host, the others stay.
    HostLabel {
        host: Uuid,
        label: Label,
    },
    ClaimId {
        host: Uuid,
        claim_id: Option<Uuid>,
    },
    NodeId {
        host: Uuid,
        node_id: Option<Uuid>,
    },
    /// The claim of this machine changed. When the claim id stored for it differs from `claim_id`, or there is
    /// no `claim_id`, the node ids of all hosts are forgotten. Apply it before storing the new claim id.
    InvalidateNodeIds {
        host: Uuid,
        claim_id: Option<Uuid>,
    },
    /// Cloud no longer knows the host: its node id is removed, and it is marked so that the next start skips it
    /// when it is ephemeral.
    UnregisterNode(Uuid),
    /// This machine has this GUID. Another host that was stored as this machine becomes a child.
    MachineGuidChanged(Uuid),
    /// Put a new chart in one batch with its dimensions, before them: clean-up removes a chart without
    /// dimensions. The store also removes a chart, with its labels, when its last dimension goes, so send
    /// [`Write::ChartLabels`] with a chart that is stored again.
    Chart(Box<Chart>),
    /// All labels of the chart: those that are not given are removed.
    ChartLabels {
        chart: Uuid,
        labels: Vec<Label>,
    },
    /// Its chart must be stored, or come earlier in the batch. If it is not, the rest of the batch is refused with
    /// [`Error::MissingChart`]: send the chart and its labels before the dimension.
    Dimension(Box<Dimension>),
    /// Removes the dimension when no data is left for it. Its chart and chart labels go with the last one.
    DeleteDimension(Uuid),
    Context {
        host: Uuid,
        context: Box<Context>,
    },
    /// Removes a stored context, and has the clean-up look at the dimensions of its charts.
    DeleteContext {
        host: Uuid,
        context: String,
    },
    /// Has the clean-up remove the dimensions of this context that have no data.
    ScheduleContextCleanup {
        host: Uuid,
        context: String,
    },
    AgentEvent {
        kind: AgentEvent,
        /// The version of the daemon.
        version: String,
        value: i64,
    },
    /// Removes events older than 30 days. Once at every start.
    PruneAgentEvents,
}

impl Write {
    /// Whether it is one of those that overtake the others.
    pub(crate) fn comes_first(&self) -> bool {
        matches!(
            self,
            Self::Host(_)
                | Self::SystemInfo { .. }
                | Self::HostLabels { .. }
                | Self::HostLabel { .. }
                | Self::ClaimId { .. }
                | Self::NodeId { .. }
                | Self::InvalidateNodeIds { .. }
                | Self::UnregisterNode(_)
                | Self::MachineGuidChanged(_)
                | Self::Chart(_)
                | Self::Dimension(_)
                | Self::DeleteDimension(_)
        )
    }

    /// Whether it says what a host is.
    pub(crate) fn describes_a_host(&self) -> bool {
        matches!(
            self,
            Self::Host(_) | Self::SystemInfo { .. } | Self::HostLabels { .. }
        )
    }

    /// Whether it is the row of a chart or of a dimension, or its end.
    pub(crate) fn is_of_a_chart(&self) -> bool {
        matches!(
            self,
            Self::Chart(_) | Self::Dimension(_) | Self::DeleteDimension(_)
        )
    }

    /// Whether it changes `context-meta.db`.
    pub(crate) fn is_for_context_db(&self) -> bool {
        matches!(self, Self::Context { .. } | Self::DeleteContext { .. })
    }

    /// The part for `context-meta.db`.
    pub(crate) fn apply_context(&self, db: &Conn) -> rusqlite::Result<()> {
        match self {
            Self::Context { host, context: c } => {
                db.execute(
                    "INSERT OR REPLACE INTO context (host_id, id, version, title, chart_type, unit, priority, \
                     first_time_t, last_time_t, deleted, family) \
                     VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11)",
                    params![
                        host.as_bytes(),
                        c.id,
                        c.version as i64,
                        c.title,
                        c.chart_type.name(),
                        c.units,
                        c.priority as i64,
                        c.first_time,
                        c.last_time,
                        c.deleted,
                        c.family
                    ],
                )?;
            }
            Self::DeleteContext { host, context } => {
                db.execute(
                    "DELETE FROM context WHERE host_id = ?1 AND id = ?2",
                    params![host.as_bytes(), context],
                )?;
            }
            _ => {}
        }
        Ok(())
    }

    /// The part for `netdata-meta.db`.
    pub(crate) fn apply_meta(&self, db: &Conn, data: &dyn DimensionData) -> Result<(), Error> {
        match self {
            Self::Host(h) => store_host(db, h)?,
            Self::SystemInfo { host, values } => {
                for (key, value) in values {
                    db.execute(
                        "INSERT OR REPLACE INTO host_info (host_id, system_key, system_value, date_created) \
                         VALUES (?1, ?2, ?3, unixepoch())",
                        params![host.as_bytes(), key, value.as_deref().unwrap_or("unknown")],
                    )?;
                }
            }
            Self::HostLabels { host, labels } => {
                db.execute(
                    "DELETE FROM host_label WHERE host_id = ?1",
                    [host.as_bytes()],
                )?;
                for label in labels {
                    store_host_label(db, host, label)?;
                }
            }
            Self::HostLabel { host, label } => store_host_label(db, host, label)?,
            Self::ClaimId { host, claim_id } => {
                db.execute(
                    "INSERT INTO node_instance (host_id, claim_id, date_created) VALUES (?1, ?2, unixepoch()) \
                     ON CONFLICT (host_id) DO UPDATE SET claim_id = excluded.claim_id",
                    params![host.as_bytes(), bytes(claim_id)],
                )?;
            }
            Self::NodeId { host, node_id } => {
                db.execute(
                    "INSERT INTO node_instance (host_id, node_id, date_created) VALUES (?1, ?2, unixepoch()) \
                     ON CONFLICT (host_id) DO UPDATE SET node_id = excluded.node_id",
                    params![host.as_bytes(), bytes(node_id)],
                )?;
            }
            Self::InvalidateNodeIds { host, claim_id } => {
                // the subquery does not depend on the row: it decides for all of them
                db.execute(
                    "UPDATE node_instance SET node_id = NULL WHERE EXISTS (SELECT 1 FROM node_instance \
                     WHERE host_id = ?1 AND (?2 IS NULL OR claim_id <> ?2))",
                    params![host.as_bytes(), bytes(claim_id)],
                )?;
            }
            Self::UnregisterNode(host) => {
                db.execute(
                    "UPDATE node_instance SET node_id = NULL WHERE host_id = ?1",
                    [host.as_bytes()],
                )?;
                db.execute(
                    "UPDATE host SET last_connected = 1 WHERE host_id = ?1",
                    [host.as_bytes()],
                )?;
            }
            Self::MachineGuidChanged(host) => {
                db.execute(
                    "UPDATE host SET hops = 1 WHERE hops = 0 AND host_id <> ?1",
                    [host.as_bytes()],
                )?;
                db.execute(
                    "DELETE FROM node_instance WHERE host_id NOT IN (SELECT host_id FROM host)",
                    [],
                )?;
            }
            Self::Chart(chart) => store_chart(db, chart)?,
            Self::ChartLabels { chart, labels } => {
                db.execute(
                    "DELETE FROM chart_label WHERE chart_id = ?1",
                    [chart.as_bytes()],
                )?;
                for label in labels {
                    db.execute(
                        "INSERT INTO chart_label (chart_id, source_type, label_key, label_value, date_created) \
                         VALUES (?1, ?2, ?3, ?4, unixepoch()) ON CONFLICT (chart_id, label_key) DO UPDATE SET \
                         source_type = excluded.source_type, label_value = excluded.label_value",
                        params![
                            chart.as_bytes(),
                            label.source & LABEL_SOURCE_MASK,
                            label.name,
                            label.value
                        ],
                    )?;
                }
            }
            Self::Dimension(dimension) => store_dimension(db, dimension)?,
            Self::DeleteDimension(id) => {
                if data.retention(*id) != DimensionRetention::Stored {
                    delete_dimension(db, *id)?;
                }
            }
            Self::DeleteContext { host, context }
            | Self::ScheduleContextCleanup { host, context } => {
                db.execute(
                    "INSERT INTO ctx_metadata_cleanup (host_id, context, date_created) \
                     VALUES (?1, ?2, unixepoch()) \
                     ON CONFLICT DO UPDATE SET date_created = excluded.date_created",
                    params![host.as_bytes(), context],
                )?;
            }
            Self::AgentEvent {
                kind,
                version,
                value,
            } => {
                db.execute(
                    "INSERT INTO agent_event_log (event_type, version, value, date_created) \
                     VALUES (?1, ?2, ?3, unixepoch())",
                    params![*kind as i32, version, value],
                )?;
            }
            Self::PruneAgentEvents => {
                db.execute(
                    "DELETE FROM agent_event_log WHERE date_created < unixepoch() - 30 * 86400",
                    [],
                )?;
            }
            Self::Context { .. } => {}
        }
        Ok(())
    }
}

/// An id as the database keeps it: a blob of 16 bytes, or NULL.
fn bytes(id: &Option<Uuid>) -> Option<&[u8; 16]> {
    id.as_ref().map(Uuid::as_bytes)
}

pub(crate) fn delete_dimension(db: &Conn, id: Uuid) -> rusqlite::Result<()> {
    db.execute("DELETE FROM dimension WHERE dim_id = ?1", [id.as_bytes()])?;
    Ok(())
}

fn store_host(db: &Conn, h: &Host) -> rusqlite::Result<()> {
    // REPLACE as in C: the trigger on the insert makes the row of node_instance
    db.execute(
        "INSERT OR REPLACE INTO host (host_id, hostname, registry_hostname, update_every, os, timezone, tags, \
         hops, memory_mode, abbrev_timezone, utc_offset, program_name, program_version, entries, \
         health_enabled, last_connected) \
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, '', ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, ?15)",
        params![
            h.id.as_bytes(),
            h.hostname,
            h.registry_hostname,
            h.update_every,
            h.os,
            h.timezone,
            h.hops,
            h.memory_mode as u8,
            h.abbrev_timezone,
            h.utc_offset,
            h.program_name,
            h.program_version,
            h.history_entries,
            h.health_enabled,
            h.last_connected
        ],
    )?;
    Ok(())
}

fn store_host_label(db: &Conn, host: &Uuid, label: &Label) -> rusqlite::Result<()> {
    db.execute(
        "INSERT INTO host_label (host_id, source_type, label_key, label_value, date_created) \
         VALUES (?1, ?2, ?3, ?4, unixepoch()) ON CONFLICT (host_id, label_key) DO UPDATE SET \
         source_type = excluded.source_type, label_value = excluded.label_value, date_created = unixepoch()",
        params![
            host.as_bytes(),
            label.source & LABEL_SOURCE_MASK,
            label.name,
            label.value
        ],
    )?;
    Ok(())
}

fn store_chart(db: &Conn, c: &Chart) -> rusqlite::Result<()> {
    db.execute(
        "INSERT INTO chart (chart_id, host_id, type, id, name, family, context, title, unit, plugin, module, \
         priority, update_every, chart_type, memory_mode, history_entries) \
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, ?15, ?16) \
         ON CONFLICT (chart_id) DO UPDATE SET type = excluded.type, id = excluded.id, name = excluded.name, \
         family = excluded.family, context = excluded.context, title = excluded.title, unit = excluded.unit, \
         plugin = excluded.plugin, module = excluded.module, priority = excluded.priority, \
         update_every = excluded.update_every, chart_type = excluded.chart_type, \
         memory_mode = excluded.memory_mode, history_entries = excluded.history_entries",
        params![
            c.id.as_bytes(),
            c.host.as_bytes(),
            c.type_,
            c.name_in_type,
            c.name.as_deref().filter(|name| !name.is_empty()),
            c.family,
            c.context,
            c.title,
            c.units,
            c.plugin,
            c.module,
            c.priority,
            c.update_every,
            c.chart_type as u8,
            c.memory_mode as u8,
            c.history_entries
        ],
    )?;
    Ok(())
}

fn store_dimension(db: &Conn, d: &Dimension) -> Result<(), Error> {
    // the chart is looked for by the same statement: a dimension without one is never loaded again
    // Unlike in C, a row moves with its identity: under another chart it would show its samples there.
    let stored = db.execute(
        "INSERT INTO dimension (dim_id, chart_id, id, name, multiplier, divisor, algorithm, options) \
         SELECT ?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8 WHERE EXISTS (SELECT 1 FROM chart WHERE chart_id = ?2) \
         ON CONFLICT (dim_id) DO UPDATE SET chart_id = excluded.chart_id, id = excluded.id, name = excluded.name, \
         multiplier = excluded.multiplier, divisor = excluded.divisor, algorithm = excluded.algorithm, \
         options = excluded.options",
        params![
            d.id.as_bytes(),
            d.chart.as_bytes(),
            d.dimension_id,
            d.name,
            d.multiplier,
            d.divisor,
            d.algorithm as u8,
            d.hidden.then_some("hidden")
        ],
    )?;
    if stored == 0 {
        return Err(Error::MissingChart {
            chart: d.chart,
            dimension: d.id,
        });
    }
    Ok(())
}
