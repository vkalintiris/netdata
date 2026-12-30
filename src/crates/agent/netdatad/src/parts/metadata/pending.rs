// SPDX-License-Identifier: GPL-3.0-or-later
//! Stores what changed in the model. The model marks the objects, and every few seconds all marked ones go to the writer. So
//! a collector never waits for the disk, and a chart that changes often is written once.
//!
//! What describes the hosts comes first, for all of them: a host without its row is not loaded at the next start. Then the
//! rows of charts and dimensions: without them the stored samples of a new dimension are lost, as the next start gives it
//! another id. Labels of charts come when no such row waits. So a stop that runs out of time loses what matters least.
//!
//! The model of a large parent changes faster than a disk takes it. So marks stay where they are while the writer is behind.
//!
//! A mark is cleared before the object is read: what changes later marks it again. When a batch is not stored, everything
//! of its host is marked, as nobody knows what of it is in the database.

use std::collections::HashMap;
use std::sync::{Arc, Weak};
use std::time::{Duration, Instant};

use nd_health::Health;
use nd_metadata::{
    Chart as ChartRow, Dimension as DimensionRow, Host as HostRow, Label, Write, Writer,
};
use nd_model::{
    Chart, ChartFlags, Dimension, DimensionFlags, Host, HostFlags, Hosts, LabelSource, Labels,
};
use nd_system_info::SystemInfo;
use parking_lot::Mutex;
use tokio::runtime::Handle;
use tokio::task::JoinHandle;
use uuid::Uuid;

use super::{Metadata, PATIENCE, time_to_flush};
use crate::boot::Agent;
use crate::frame::Parts;
use crate::shutdown::Step;

/// C looks every 5 seconds. A child that replicates fills pages within seconds, and its samples should not be on the disk
/// long before the rows that say whose they are.
const EVERY: Duration = Duration::from_secs(1);
/// The writer makes one transaction of a batch when nobody else wants the database. The keys are random, so a small one
/// writes almost as many pages as a large one: with 2000 changes each, storing a large parent takes six times longer. A
/// chart is never split from its dimensions.
const BATCH: usize = 20_000;
/// Changes that wait for the writer before the next ones are read from the model.
const MOST_WAITING: usize = 2 * BATCH;

pub fn rows(labels: &Labels) -> Vec<Label> {
    labels
        .iter()
        .map(|label| Label {
            name: label.name.to_string(),
            value: label.value.to_string(),
            source: label.source.bits(),
        })
        .collect()
}

pub fn labels(rows: Vec<Label>) -> Labels {
    let mut labels = Labels::default();
    for row in rows {
        labels.set(
            &row.name,
            &row.value,
            LabelSource::from_bits_truncate(row.source),
        );
    }
    labels
}

fn host_row(host: &Host, health: &Health) -> HostRow {
    let info = host.info();
    HostRow {
        id: host.machine_guid,
        hostname: info.hostname.to_string(),
        registry_hostname: info.registry_hostname.to_string(),
        update_every: i32::try_from(info.update_every).unwrap_or(i32::MAX),
        os: info.os.to_string(),
        timezone: info.timezone.to_string(),
        hops: info.system.hops.into(),
        memory_mode: host.mode,
        abbrev_timezone: info.abbreviated_timezone.to_string(),
        utc_offset: info.utc_offset,
        program_name: info.program_name.to_string(),
        program_version: info.program_version.to_string(),
        history_entries: host.history.into(),
        health_enabled: health.is_host_on(host),
        last_connected: host.last_connected(),
    }
}

fn chart_row(host: &Host, chart: &Chart) -> ChartRow {
    let info = chart.info();
    let (type_, name_in_type) = chart.id.split_once('.').unwrap_or((&chart.id, ""));
    ChartRow {
        id: chart.uuid,
        host: host.machine_guid,
        type_: type_.to_owned(),
        name_in_type: name_in_type.to_owned(),
        name: Some(chart.name_part.to_string()).filter(|name| !name.is_empty()),
        family: info.family.to_string(),
        context: info.context.to_string(),
        title: info.title.to_string(),
        units: info.units.to_string(),
        plugin: info.plugin.to_string(),
        module: info.module.to_string(),
        priority: info.priority.into(),
        update_every: i32::try_from(chart.update_every()).unwrap_or(i32::MAX),
        chart_type: info.chart_type,
        memory_mode: chart.mode,
        history_entries: host.history.into(),
    }
}

fn dimension_row(chart: &Chart, dimension: &Dimension) -> DimensionRow {
    let info = dimension.info();
    DimensionRow {
        id: dimension.uuid,
        chart: chart.uuid,
        dimension_id: dimension.id.to_string(),
        name: info.name.to_string(),
        multiplier: info.multiplier,
        divisor: info.divisor,
        algorithm: info.algorithm,
        hidden: info.hidden,
    }
}

/// Everything of a host is to be stored again.
fn mark_all(host: &Host) {
    for chart in host.charts() {
        chart.set_flags(ChartFlags::METADATA_UPDATE);
        for dimension in chart.dimensions() {
            dimension.set_flags(DimensionFlags::METADATA_UPDATE);
        }
    }
    host.set_flags(
        HostFlags::METADATA_INFO | HostFlags::METADATA_LABELS | HostFlags::METADATA_UPDATE,
    );
}

/// What is marked of the host itself: its row, its system information, its labels.
fn of_host(host: &Host, health: &Health, batch: &mut Vec<Write>) {
    let flags = host.clear_flags(HostFlags::METADATA_INFO | HostFlags::METADATA_LABELS);
    if flags.contains(HostFlags::METADATA_INFO) {
        batch.push(Write::Host(Box::new(host_row(host, health))));
        batch.push(Write::SystemInfo {
            host: host.machine_guid,
            values: system_rows(&host.info().system),
        });
    }
    if flags.contains(HostFlags::METADATA_LABELS) {
        batch.push(Write::HostLabels {
            host: host.machine_guid,
            labels: rows(&host.labels()),
        });
    }
}

/// What C stores. The other fields a C daemon would read back, as the text `unknown` where we have nothing.
fn system_rows(system: &SystemInfo) -> Vec<(String, Option<String>)> {
    system
        .stored()
        .map(|(key, value)| (key.to_owned(), value.map(str::to_owned)))
        .collect()
}

/// The rows of the chart and its dimensions. Whether that of the chart was marked.
fn of_chart(host: &Host, chart: &Chart, batch: &mut Vec<Write>) -> bool {
    let flags = chart.clear_flags(ChartFlags::METADATA_UPDATE);
    let is_marked = flags.contains(ChartFlags::METADATA_UPDATE);
    if is_marked {
        batch.push(Write::Chart(Box::new(chart_row(host, chart))));
    }
    for dimension in chart.dimensions() {
        let marked = dimension.clear_flags(DimensionFlags::METADATA_UPDATE);
        if marked.contains(DimensionFlags::METADATA_UPDATE)
            && !marked.contains(DimensionFlags::REMOVED)
        {
            let row = dimension_row(chart, &dimension);
            batch.push(Write::Dimension(Box::new(row)));
        }
    }
    is_marked
}

/// The changes of some hosts.
#[derive(Default)]
struct Batch {
    writes: Vec<Write>,
    hosts: Vec<Weak<Host>>,
}

impl Batch {
    fn submit(&mut self, metadata: &Metadata) {
        let Self { writes, hosts } = std::mem::take(self);
        if writes.is_empty() {
            return;
        }
        metadata.submit(writes, move |e| {
            for host in hosts.iter().filter_map(Weak::upgrade) {
                tracing::error!(
                    "METADATA: 'host:{}': what changed was not stored, and is stored again: {e}",
                    host.info().hostname
                );
                mark_all(&host);
            }
        });
    }
}

/// Waits until not more than [`MOST_WAITING`] of what `waiting` counts wait. `false` at `until`, or when the disk takes nothing for so
/// long that nobody waits any longer.
fn has_room(writer: &Writer, waiting: impl Fn(&Writer) -> usize, until: Instant) -> bool {
    let (mut made, mut since) = (writer.made(), Instant::now());
    while waiting(writer) > MOST_WAITING {
        let now = Instant::now();
        if writer.made() != made {
            (made, since) = (writer.made(), now);
        }
        if now >= until || now >= since + PATIENCE {
            return false;
        }
        std::thread::sleep(Duration::from_millis(5));
    }
    true
}

/// A chart whose row is on its way to the database, and whose labels are not yet.
struct Description(Weak<Host>, Weak<Chart>);

struct Pending {
    metadata: Arc<Metadata>,
    hosts: Arc<Hosts>,
    health: Arc<Health>,
    /// What is still to be described, by the id of the chart. It stays here while the writer has better to do.
    later: Mutex<HashMap<Uuid, Description>>,
}

impl Pending {
    /// Queues what is marked, as fast as the writer takes it. What is left at `until` is queued by the next call.
    fn store(&self, until: Instant) -> bool {
        self.store_rows(until) && self.store_descriptions(until)
    }

    fn store_rows(&self, until: Instant) -> bool {
        let writer = self.metadata.writer();
        let mut batch = Batch::default();
        let mut marked = Vec::new();
        for host in self.hosts.all() {
            let flags = host.flags();
            if flags.intersects(HostFlags::ARCHIVED | HostFlags::REMOVED)
                || !flags.contains(HostFlags::METADATA_UPDATE)
            {
                continue;
            }
            host.clear_flags(HostFlags::METADATA_UPDATE);
            batch.hosts.push(Arc::downgrade(&host));
            of_host(&host, &self.health, &mut batch.writes);
            marked.push(host);
        }
        batch.submit(&self.metadata);
        let mut marked = marked.into_iter();
        while let Some(host) = marked.next() {
            let weak = Arc::downgrade(&host);
            batch.hosts.push(weak.clone());
            for chart in host.charts() {
                if of_chart(&host, &chart, &mut batch.writes) {
                    let new = Description(weak.clone(), Arc::downgrade(&chart));
                    self.later.lock().insert(chart.uuid, new);
                }
                if batch.writes.len() >= BATCH {
                    batch.submit(&self.metadata);
                    batch.hosts.push(weak.clone());
                    if !has_room(writer, Writer::waiting_first, until) {
                        for host in std::iter::once(host).chain(marked) {
                            host.set_flags(HostFlags::METADATA_UPDATE);
                        }
                        return false;
                    }
                }
            }
        }
        batch.submit(&self.metadata);
        true
    }

    fn store_descriptions(&self, until: Instant) -> bool {
        let writer = self.metadata.writer();
        let mut batch = Batch::default();
        let mut later = std::mem::take(&mut *self.later.lock()).into_iter();
        while let Some((_, Description(host, chart))) = later.next() {
            if let Some(chart) = chart.upgrade() {
                batch.writes.push(Write::ChartLabels {
                    chart: chart.uuid,
                    labels: rows(&chart.labels()),
                });
            }
            if !batch.hosts.last().is_some_and(|last| last.ptr_eq(&host)) {
                batch.hosts.push(host);
            }
            if batch.writes.len() >= BATCH {
                batch.submit(&self.metadata);
                if !has_room(writer, Writer::waiting, until) {
                    // what was marked meanwhile is newer
                    let mut kept = self.later.lock();
                    for (id, description) in later {
                        kept.entry(id).or_insert(description);
                    }
                    return false;
                }
            }
        }
        batch.submit(&self.metadata);
        true
    }
}

/// Stores the changes until collection has ended, and then the last ones.
pub fn start(parts: &mut Parts, agent: &Agent) {
    let pending = Arc::new(Pending {
        metadata: agent.metadata.clone(),
        hosts: agent.hosts.clone(),
        health: agent.health.clone(),
        later: Mutex::default(),
    });
    // the last changes of a large parent take long: they are written while the storage writes its own
    let last: Arc<Mutex<Option<JoinHandle<()>>>> = Arc::default();
    let begun = last.clone();
    parts.on_stop(
        Step::Metadata,
        "last changes of the metadata",
        move || async move {
            let last = begun.lock().take();
            if let Some(last) = last {
                let _ = last.await;
            }
        },
    );
    let at_end = pending.clone();
    parts.on_stop_with_time(Step::Workers, "changes of the metadata", move |left| {
        let until = Instant::now() + time_to_flush(left);
        *last.lock() = Some(Handle::current().spawn_blocking(move || {
            if !at_end.store(until) {
                tracing::error!("METADATA: not all of the last changes were stored in time");
            }
        }));
    });
    parts.every_blocking(Step::Workers, "metadata", EVERY, move || {
        pending.store(Instant::now() + 5 * EVERY);
    });
}

#[cfg(test)]
mod tests {
    use nd_system_info::SystemField;

    use super::*;

    #[test]
    fn the_system_of_a_host_is_stored_as_c_stores_it() {
        let mut system = SystemInfo::default();
        system.set(SystemField::KernelName, Some("Linux"));
        system.set(SystemField::HostOsLabelName, Some("Debian"));
        let rows = system_rows(&system);
        assert_eq!(rows.len(), 27);
        let value = |key: &str| rows.iter().find(|(name, _)| name == key).cloned();
        let kernel = value("NETDATA_SYSTEM_KERNEL_NAME").and_then(|row| row.1);
        assert_eq!(kernel.as_deref(), Some("Linux"));
        assert_eq!(
            value("NETDATA_SYSTEM_ARCHITECTURE").map(|row| row.1),
            Some(None)
        );
        assert_eq!(value("NETDATA_HOST_OS_LABEL_NAME"), None);
    }
}
