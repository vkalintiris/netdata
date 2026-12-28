// SPDX-License-Identifier: GPL-3.0-or-later
//! What the alerts of `alerts.d` need to know of the nodes. They name a node by its GUID.

use crate::interface::{self as c, Bytes, ChartState};

/// `None` if the chart, or its node, is not in memory.
#[must_use]
pub fn chart(node: &[u8], id: &[u8]) -> Option<ChartState> {
    let mut state = ChartState::default();
    // SAFETY: the texts and the place for the answer are valid for the call.
    let is_found = unsafe { c::nd_health_chart(Bytes::of(node), Bytes::of(id), &mut state) };
    is_found.then_some(state)
}
