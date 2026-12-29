// SPDX-License-Identifier: GPL-3.0-or-later
//! A chart that the cleanup of obsolete charts removed while the lines of it were arriving is defined again.

use std::sync::Arc;

use nd_base::Seconds;
use nd_model::{Chart, ChartFlags, ChartSpec, DimensionFlags, DimensionSpec, Host};

use crate::cache::ChartState;

/// Defines the chart of `state` and the dimensions the peer named, from what the removed ones were.
pub(crate) fn redefine(host: &Arc<Host>, state: &mut ChartState, now: Seconds) {
    let old = state.chart.clone();
    let chart = match host.chart_by_id(&old.id) {
        // somebody else defined it meanwhile: theirs is newer than what we know
        Some(chart) if !chart.flags().contains(ChartFlags::REMOVED) => chart,
        _ => match define(host, &old, now) {
            Some(chart) => chart,
            None => return,
        },
    };
    for dim in &mut state.dims {
        if let Some(known) = chart.dimension(&dim.dim.id) {
            dim.dim = known;
            continue;
        }
        let info = dim.dim.info().clone();
        let spec = DimensionSpec {
            id: &dim.dim.id,
            name: &info.name,
            algorithm: info.algorithm,
            multiplier: info.multiplier,
            divisor: info.divisor,
            hidden: info.hidden,
            ignore_resets: info.ignore_resets,
            float: info.float,
            obsolete: dim.dim.flags().contains(DimensionFlags::OBSOLETE),
        };
        if let Ok(made) = chart.define_dimension(&spec, now) {
            dim.dim = made;
        }
    }
    state.chart = chart;
}

fn define(host: &Arc<Host>, old: &Arc<Chart>, now: Seconds) -> Option<Arc<Chart>> {
    let info = old.info().clone();
    let flags = old.flags();
    let spec = ChartSpec {
        type_id: &old.type_id,
        id: old.id.get(old.type_id.len() + 1..)?,
        name: &old.name_part,
        title: &info.title,
        units: &info.units,
        family: &info.family,
        context: &info.context,
        plugin: &info.plugin,
        module: &info.module,
        priority: info.priority,
        update_every: old.update_every(),
        chart_type: info.chart_type,
        obsolete: false,
        hidden: flags.contains(ChartFlags::HIDDEN),
        store_first: flags.contains(ChartFlags::STORE_FIRST),
    };
    let chart = host.define_chart(&spec, now).ok()?;
    let labels = old.labels().clone();
    chart.change_labels(|known| {
        known.merge(&labels);
    });
    for (name, value) in old.variables.all() {
        chart.set_variable(&name, value);
    }
    tracing::info!(chart = %&*chart.id, "the chart was removed while it was collected: defined again");
    Some(chart)
}
