// SPDX-License-Identifier: GPL-3.0-or-later
//! `/api/v1/info`: the agent and one node, in the form that installers, scripts and old dashboards read.
//! C: `api_v1_info.c`, `api-v1-info-fields.c`.

use std::collections::HashSet;
use std::sync::Arc;

use nd_model::{Host, HostFlags};
use nd_text::JsonWriter;

use super::describe::{AgentView, DaemonFacts, HealthState};
use super::pretty;
use crate::{ApiError, Call, Caller, Operation, Reply};

pub struct InfoV1 {
    pub view: Arc<AgentView>,
    pub daemon: Arc<dyn DaemonFacts>,
}

fn is_orphan(host: &Host) -> bool {
    !host.is_localhost && host.flags().contains(HostFlags::ORPHAN)
}

impl InfoV1 {
    fn write_mirrored(&self, json: &mut JsonWriter, hosts: &[Arc<Host>]) {
        json.member_add_uint64("hosts-available", hosts.len() as u64);
        json.member_add_array("mirrored_hosts");
        for host in hosts {
            json.add_array_item_string(&*host.info().hostname);
        }
        json.array_close();
        json.member_add_array("mirrored_hosts_status");
        let reachable = hosts.iter().filter(|h| !is_orphan(h));
        for host in reachable.chain(hosts.iter().filter(|h| is_orphan(h))) {
            let info = host.info();
            json.add_array_item_object();
            json.member_add_string("hostname", &*info.hostname);
            let hops = if host.is_localhost {
                0
            } else {
                info.system.hops
            };
            json.member_add_int64("hops", hops.into());
            json.member_add_boolean("reachable", !is_orphan(host));
            json.member_add_string("guid", &*host.machine_guid_text);
            let node_id = host.node_id.load_full();
            json.member_add_uuid("node_id", node_id.as_deref().map(|id| id.as_bytes()));
            let claim_id = self.daemon.claim_id(host).map(|id| id.to_string());
            json.member_add_string_opt("claim_id", claim_id.as_deref());
            json.object_close();
        }
        json.array_close();
    }

    /// One entry for each pair of plugin and module that has a chart to show.
    fn write_collectors(json: &mut JsonWriter, host: &Host) {
        json.member_add_array("collectors");
        let mut seen = HashSet::new();
        for chart in host.charts() {
            if !chart.is_available_for_viewers() {
                continue;
            }
            let info = chart.info();
            if seen.insert((info.plugin.clone(), info.module.clone())) {
                json.add_array_item_object();
                json.member_add_string("plugin", &*info.plugin);
                json.member_add_string("module", &*info.module);
                json.object_close();
            }
        }
        json.array_close();
    }

    fn write_daemon(&self, json: &mut JsonWriter, host: &Arc<Host>) {
        let d = &self.daemon;
        json.member_add_boolean("cloud-enabled", true);
        json.member_add_boolean("cloud-available", true);
        json.member_add_boolean("agent-claimed", d.claimed());
        json.member_add_boolean("aclk-available", d.cloud_online());
        json.member_add_string("memory-mode", host.mode.name());
        json.member_add_uint64("multidb-disk-quota", d.disk_quota_mb());
        json.member_add_uint64("page-cache-size", d.page_cache_mb());
        json.member_add_boolean("web-enabled", d.web_enabled());
        json.member_add_boolean("stream-enabled", d.stream_enabled());
        json.member_add_boolean("stream-compression", d.stream_compression(host));
        json.member_add_boolean("https-enabled", true);
        json.member_add_string("buildinfo", self.view.build.features());
        json.member_add_string("release-channel", d.release_channel());
        json.member_add_string_opt("notification-methods", d.notification_methods().as_deref());
        json.member_add_boolean("exporting-enabled", d.exporting_enabled());
        json.member_add_string("exporting-connectors", d.exporting_connectors());
        json.member_add_uint64("allmetrics-prometheus-used", d.prometheus_hits());
        json.member_add_uint64("allmetrics-shell-used", d.shell_hits());
        json.member_add_uint64("allmetrics-json-used", d.json_hits());
        json.member_add_uint64("dashboard-used", d.dashboard_hits());
    }
}

impl Operation for InfoV1 {
    type Request = ();

    fn parse(&self, _: &Call<'_>) -> Result<(), ApiError> {
        Ok(())
    }

    fn run(&self, caller: &Caller<'_>, (): &()) -> Result<Reply, ApiError> {
        if !self.daemon.ready() {
            return Err(ApiError::unavailable());
        }
        let view = &self.view;
        let host = view
            .hosts
            .by_guid(&caller.host.machine_guid)
            .ok_or_else(|| ApiError::not_found("Host is not found"))?;
        let info = host.info();
        let mut json = pretty();
        json.member_add_string("version", &*info.program_version);
        json.member_add_string("uid", &*host.machine_guid_text);
        self.write_mirrored(&mut json, &view.hosts.all());

        let (normal, warning, critical) = match view.alerts.health(&host) {
            HealthState::Disabled => (0, 0, 0),
            HealthState::Initializing(n) | HealthState::Online(n) => (
                n.clear + n.undefined + n.uninitialized,
                n.warning,
                n.critical,
            ),
        };
        json.member_add_object("alarms");
        json.member_add_uint64("normal", normal);
        json.member_add_uint64("warning", warning);
        json.member_add_uint64("critical", critical);
        json.object_close();

        info.system.to_json_v1(&mut json);
        json.member_add_object("host_labels");
        host.labels().write_json(&mut json);
        json.object_close();
        view.agent.write_functions(&host, &mut json);
        Self::write_collectors(&mut json, &host);
        self.write_daemon(&mut json, &host);

        let local = view.hosts.localhost();
        let (mut charts, mut metrics) = (0u64, 0u64);
        for chart in local.iter().flat_map(|host| host.charts()) {
            if !chart.is_available_for_viewers() {
                continue;
            }
            charts += 1;
            metrics += chart
                .dimensions()
                .iter()
                .filter(|d| {
                    !d.info().hidden && !d.flags().contains(nd_model::DimensionFlags::OBSOLETE)
                })
                .count() as u64;
        }
        json.member_add_uint64("charts-count", charts);
        json.member_add_uint64("metrics-count", metrics);

        json.member_add_object("ml-info");
        view.ml.write_info(&host, &mut json);
        json.object_close();
        Ok(Reply::json(json.finalize()))
    }
}
