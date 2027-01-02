// SPDX-License-Identifier: GPL-3.0-or-later
//! Applies the charts of a flush to a host of the data model.

use std::{collections::HashMap, sync::Arc};

use nd_base::{DbMode, Seconds};
use nd_model::{
    Chart, ChartFlags, Dimension, Host,
    collect::{Now, Timing},
};

use crate::chart::{ChartDef, ChartUpdate, DimensionDef, Flush};

/// The longest round robin of a memory engine: a year of seconds.
const ENTRIES_MAX: u32 = 86_400 * 365;
const ENTRIES_MIN: u32 = 5;
/// Mode `ram` fills whole memory pages.
const ENTRIES_PER_PAGE: u32 = 1024;

struct Known {
    /// The definition that was applied: a new one is another allocation.
    def: Arc<ChartDef>,
    chart: Arc<Chart>,
    /// In the order of the definition.
    dimensions: Vec<Arc<Dimension>>,
}

/// The charts of StatsD in one host.
pub struct HostCharts {
    host: Arc<Host>,
    /// Those that are collected, by the id of their definition.
    charts: HashMap<String, Known>,
}

impl HostCharts {
    pub fn new(host: Arc<Host>) -> Self {
        Self {
            host,
            charts: HashMap::new(),
        }
    }

    /// Collects what a flush returned: `now` stamps the samples.
    pub fn apply(&mut self, flush: &Flush, now: Now) {
        for update in &flush.charts {
            self.collect(update, now);
        }
        let today = seconds(now);
        for id in &flush.obsolete {
            let known = self.charts.remove(id);
            let chart = known.map(|known| known.chart);
            if let Some(chart) = chart.or_else(|| self.host.chart_by_id(id)) {
                chart.set_obsolete(today);
            }
        }
    }

    fn collect(&mut self, update: &ChartUpdate, now: Now) {
        let id = &update.chart.id;
        // the second time when the model removed what we knew
        for _ in 0..2 {
            let is_current = self.charts.get(id).is_some_and(|known| {
                Arc::ptr_eq(&known.def, &update.chart)
                    && !known.chart.flags().contains(ChartFlags::REMOVED)
            });
            if !is_current {
                let Some(known) = define(&self.host, &update.chart, seconds(now)) else {
                    return;
                };
                self.charts.insert(id.clone(), known);
            }
            if self
                .charts
                .get(id)
                .is_some_and(|known| known.store(&update.values, now))
            {
                return;
            }
            self.charts.remove(id);
        }
    }
}

impl Known {
    /// False when the model does not have the chart or a dimension any more.
    fn store(&self, values: &[Option<i64>], now: Now) -> bool {
        let Ok(mut update) = self.chart.begin_update(now) else {
            return false;
        };
        for (dimension, value) in self.dimensions.iter().zip(values) {
            if let Some(value) = *value
                && update.set(dimension, value).is_err()
            {
                return false;
            }
        }
        update.finish(Timing::Now);
        true
    }
}

fn seconds(now: Now) -> Seconds {
    Seconds::try_from(now.wall / 1_000_000).unwrap_or(Seconds::MAX)
}

/// Without `type.` at its start.
fn without_type<'a>(text: &'a str, type_id: &str) -> &'a str {
    text.strip_prefix(type_id)
        .and_then(|rest| rest.strip_prefix('.'))
        .unwrap_or(text)
}

/// Creates the chart or brings it up to date, with all its dimensions. None when the host takes no charts.
fn define(host: &Arc<Host>, def: &Arc<ChartDef>, now: Seconds) -> Option<Known> {
    let chart = host
        .define_chart(
            &nd_model::ChartSpec {
                type_id: &def.type_id,
                id: without_type(&def.id, &def.type_id),
                // a name that only repeats the id would be kept as one of its own, and shown so after a restart
                name: if def.name == def.id {
                    ""
                } else {
                    without_type(&def.name, &def.type_id)
                },
                title: &def.title,
                units: &def.units,
                family: &def.family,
                context: &def.context,
                plugin: def.plugin(),
                module: &def.module,
                priority: i32::try_from(def.priority).unwrap_or(if def.priority < 0 {
                    i32::MIN
                } else {
                    i32::MAX
                }),
                update_every: def.update_every,
                chart_type: def.chart_type,
                obsolete: false,
                hidden: def.hidden,
                store_first: def.store_first,
            },
            now,
        )
        .inspect_err(|error| tracing::debug!("STATSD: cannot create chart {}: {error}", def.id))
        .ok()?;
    if let Some(history) = def.history {
        set_history(&chart, history);
    }
    let dimensions = def
        .dimensions
        .iter()
        .map(|dimension| define_dimension(&chart, dimension, now))
        .collect::<Option<_>>()?;
    Some(Known {
        def: def.clone(),
        chart,
        dimensions,
    })
}

/// The `history` of an application, for a memory engine and only before the first dimension, as C.
fn set_history(chart: &Chart, history: u32) {
    let entries = history.clamp(ENTRIES_MIN, ENTRIES_MAX);
    let entries = match chart.mode {
        DbMode::Alloc => entries,
        DbMode::Ram => entries.next_multiple_of(ENTRIES_PER_PAGE),
        DbMode::None | DbMode::DbEngine => return,
    };
    let mut collection = chart.lock_collection();
    if collection.dimensions().is_empty() {
        collection.entries = entries;
    }
}

fn define_dimension(
    chart: &Arc<Chart>,
    def: &DimensionDef,
    now: Seconds,
) -> Option<Arc<Dimension>> {
    // without a name of its own a new dimension keeps its id as it is, a name that was given is cleaned
    let is_new = chart.dimension(&def.id).is_none();
    let name = if is_new && def.name == def.id {
        ""
    } else {
        &def.name
    };
    chart
        .define_dimension(
            &nd_model::DimensionSpec {
                id: &def.id,
                name,
                algorithm: def.algorithm,
                multiplier: def.multiplier,
                divisor: def.divisor,
                hidden: def.hidden,
                ignore_resets: def.ignore_resets,
                float: false,
                obsolete: false,
            },
            now,
        )
        .inspect_err(|error| {
            tracing::debug!("STATSD: cannot create dimension {}: {error}", def.id);
        })
        .ok()
}

#[cfg(test)]
mod tests;
