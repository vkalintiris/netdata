// SPDX-License-Identifier: GPL-3.0-or-later
//! Stores what changed in the model. The model marks the objects, and every few seconds all marked ones go to the writer. So
//! a collector never waits for the disk, and a chart that changes often is written once.
//!
//! The model of a large parent changes faster than a disk takes it. So marks stay where they are while the writer is behind.
//!
//! A mark is cleared before the object is read: what changes later marks it again. When a batch is not stored, everything
//! of its host is marked, as nobody knows what of it is in the database.

use std::sync::{Arc, Weak};
use std::time::{Duration, Instant};

use nd_health::Health;
use nd_metadata::{Chart as ChartRow, Dimension as DimensionRow, Host as HostRow, Label, Write};
use nd_model::{
    Chart, ChartFlags, Dimension, DimensionFlags, Host, HostFlags, Hosts, LabelSource, Labels,
};
use nd_system_info::SYSTEM_FIELDS;
use parking_lot::Mutex;
use tokio::task::JoinHandle;

use super::{Metadata, PATIENCE};
use crate::frame::Parts;
use crate::shutdown::Step;

/// As C looks (`METADATA_HOST_CHECK_INTERVAL`).
const EVERY: Duration = Duration::from_secs(5);
/// One batch is one transaction, in which the clean-up and others wait. The keys are random, so a small one writes almost
/// as many pages as a large one: with 2000 changes each, storing a large parent takes six times longer. A chart is never
/// split.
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

fn of_host(host: &Host, health: &Health, batch: &mut Vec<Write>) {
    let flags = host.clear_flags(HostFlags::METADATA_INFO | HostFlags::METADATA_LABELS);
    if flags.contains(HostFlags::METADATA_INFO) {
        batch.push(Write::Host(Box::new(host_row(host, health))));
        let system = host.info().system.clone();
        let values = SYSTEM_FIELDS.iter().filter_map(|field| {
            let value = system.get(field.field).map(str::to_owned);
            Some((field.key?.to_owned(), value))
        });
        batch.push(Write::SystemInfo {
            host: host.machine_guid,
            values: values.collect(),
        });
    }
    if flags.contains(HostFlags::METADATA_LABELS) {
        batch.push(Write::HostLabels {
            host: host.machine_guid,
            labels: rows(&host.labels()),
        });
    }
}

fn of_chart(host: &Host, chart: &Chart, batch: &mut Vec<Write>) {
    if chart
        .clear_flags(ChartFlags::METADATA_UPDATE)
        .contains(ChartFlags::METADATA_UPDATE)
    {
        batch.push(Write::Chart(Box::new(chart_row(host, chart))));
        batch.push(Write::ChartLabels {
            chart: chart.uuid,
            labels: rows(&chart.labels()),
        });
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

/// Waits until the writer has caught up. `false` when it has not in time.
fn has_room(metadata: &Metadata, until: Instant) -> bool {
    while metadata.waiting() > MOST_WAITING {
        if Instant::now() >= until {
            return false;
        }
        std::thread::sleep(Duration::from_millis(5));
    }
    true
}

/// Queues what is marked, as fast as the writer takes it. What is left at `until` keeps its marks.
fn store(metadata: &Metadata, hosts: &Hosts, health: &Health, until: Instant) -> bool {
    let mut batch = Batch::default();
    for host in hosts.all() {
        let flags = host.flags();
        if flags.intersects(HostFlags::ARCHIVED | HostFlags::REMOVED)
            || !flags.contains(HostFlags::METADATA_UPDATE)
        {
            continue;
        }
        host.clear_flags(HostFlags::METADATA_UPDATE);
        batch.hosts.push(Arc::downgrade(&host));
        of_host(&host, health, &mut batch.writes);
        for chart in host.charts() {
            of_chart(&host, &chart, &mut batch.writes);
            if batch.writes.len() >= BATCH {
                batch.submit(metadata);
                batch.hosts.push(Arc::downgrade(&host));
                if !has_room(metadata, until) {
                    host.set_flags(HostFlags::METADATA_UPDATE);
                    return false;
                }
            }
        }
    }
    batch.submit(metadata);
    true
}

/// Stores the changes until collection has ended, and then the last ones.
pub fn start(
    parts: &mut Parts,
    metadata: &Arc<Metadata>,
    hosts: &Arc<Hosts>,
    health: &Arc<Health>,
) {
    let store = {
        let (metadata, hosts, health) = (metadata.clone(), hosts.clone(), health.clone());
        move |patience| store(&metadata, &hosts, &health, Instant::now() + patience)
    };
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
    let store_last = store.clone();
    parts.on_stop(
        Step::Workers,
        "changes of the metadata",
        move || async move {
            *last.lock() = Some(tokio::task::spawn_blocking(move || {
                if !store_last(PATIENCE) {
                    tracing::error!("METADATA: not all of the last changes were stored in time");
                }
            }));
        },
    );
    parts.every_blocking(Step::Workers, "metadata", EVERY, move || {
        store(EVERY);
    });
}
