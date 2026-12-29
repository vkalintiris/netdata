// SPDX-License-Identifier: GPL-3.0-or-later
//! The capabilities the Agent announces (`aclk_capas.c`).

use nd_cloud_proto::Capability;

use crate::agent::{AgentCapabilities, NodeCapabilities};

const HTTP_API_VERSION: u32 = 7;

fn capability(name: &str, version: u32, enabled: bool) -> Capability<'_> {
    Capability {
        name,
        version,
        enabled,
    }
}

pub(crate) fn agent(a: &AgentCapabilities) -> Vec<Capability<'static>> {
    vec![
        capability("json", 2, false),
        capability("proto", 1, true),
        capability("ml", u32::from(a.ml_capable), a.ml_enabled),
        capability("mc", a.metric_correlations_version, true),
        capability("ctx", 1, true),
        capability("funcs", 1, true),
        capability("http_api_v2", HTTP_API_VERSION, true),
        capability("health", 2, a.health_enabled),
        capability("req_cancel", 1, true),
        capability("dyncfg", 2, true),
    ]
}

pub(crate) fn node(a: &AgentCapabilities, n: &NodeCapabilities) -> Vec<Capability<'static>> {
    vec![
        capability("proto", 1, true),
        capability("ml", u32::from(a.ml_capable), n.ml_enabled),
        capability("mc", a.metric_correlations_version, true),
        capability("ctx", 1, true),
        capability("funcs", u32::from(n.functions), n.functions),
        capability("http_api_v2", HTTP_API_VERSION, true),
        capability("health", 2, n.health_enabled),
        capability("req_cancel", 1, true),
        capability("dyncfg", 2, n.dyncfg),
    ]
}
