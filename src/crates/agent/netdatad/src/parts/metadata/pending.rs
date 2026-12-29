// SPDX-License-Identifier: GPL-3.0-or-later
//! Stores what changed in the model. The model marks the objects, and every few seconds all marked ones go to the writer. So
//! a collector never waits for the disk, and a chart that changes often is written once.
//!
//! A mark is cleared before the object is read: what changes later marks it again. When a batch is not stored, everything
//! of its host is marked, as nobody knows what of it is in the database.

use std::sync::{Arc, Weak};
use std::time::Duration;

use nd_health::Health;
use nd_metadata::{Chart as ChartRow, Dimension as DimensionRow, Host as HostRow, Label, Write};
use nd_model::{
    Chart, ChartFlags, Dimension, DimensionFlags, Host, HostFlags, Hosts, LabelSource, Labels,
};
use nd_system_info::SYSTEM_FIELDS;

use super::Metadata;
use crate::frame::Parts;
use crate::shutdown::Step;

/// As C looks (`METADATA_HOST_CHECK_INTERVAL`).
const EVERY: Duration = Duration::from_secs(5);
/// One batch is one transaction, in which the clean-up and others wait. A chart is never split.
const BATCH: usize = 2000;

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

fn submit(metadata: &Metadata, host: &Arc<Host>, batch: Vec<Write>) {
    if batch.is_empty() {
        return;
    }
    let host = Arc::downgrade(host);
    metadata.submit(batch, move |e| {
        let Some(host) = Weak::upgrade(&host) else {
            return;
        };
        tracing::error!(
            "METADATA: 'host:{}': what changed was not stored, and is stored again: {e}",
            host.info().hostname
        );
        mark_all(&host);
    });
}

/// Queues everything that is marked.
fn store(metadata: &Metadata, hosts: &Hosts, health: &Health) {
    for host in hosts.all() {
        let flags = host.flags();
        if flags.intersects(HostFlags::ARCHIVED | HostFlags::REMOVED)
            || !flags.contains(HostFlags::METADATA_UPDATE)
        {
            continue;
        }
        host.clear_flags(HostFlags::METADATA_UPDATE);
        let mut batch = Vec::new();
        of_host(&host, health, &mut batch);
        for chart in host.charts() {
            of_chart(&host, &chart, &mut batch);
            if batch.len() >= BATCH {
                submit(metadata, &host, std::mem::take(&mut batch));
            }
        }
        submit(metadata, &host, batch);
    }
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
        move || store(&metadata, &hosts, &health)
    };
    parts.on_stop_blocking(Step::Workers, "changes of the metadata", store.clone());
    parts.every_blocking(Step::Workers, "metadata", EVERY, store);
}
