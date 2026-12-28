// SPDX-License-Identifier: GPL-3.0-or-later
//! What the alerts of `alerts.d` need to know of the nodes. They name a node by its GUID.

use netdata_agent::ChartState;

use crate::entry::agent;

/// `None` if the chart is not in memory, or its node is gone or about to go.
#[must_use]
pub fn chart(node: &[u8], id: &[u8]) -> Option<ChartState> {
    let host = agent().host(node)?.pin().ok()?;
    Some(host.chart(id)?.get().state())
}
