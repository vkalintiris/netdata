// SPDX-License-Identifier: GPL-3.0-or-later
//! StatsD through its public interface: lines and sockets in, charts out.

mod c_recordings;
mod flush;
mod server;

use nd_statsd::{ChartUpdate, Flush};

pub fn chart<'a>(flush: &'a Flush, id: &str) -> Option<&'a ChartUpdate> {
    flush.charts.iter().find(|u| u.chart.id == id)
}

pub fn values(flush: &Flush, id: &str) -> Vec<Option<i64>> {
    chart(flush, id).unwrap().values.clone()
}
