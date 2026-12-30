// SPDX-License-Identifier: GPL-3.0-or-later
//! The entries of `nodes`.

use std::sync::Arc;

use nd_model::{Host, HostStatus, IngestStatus, IngestType, Replicating};
use nd_text::JsonWriter;

use super::request::Asked;
use super::{AgentView, HealthState, Link, What};
use crate::Watch;
use crate::names::ContextsOptions as O;

/// The names of the members that identify things, short or long.
pub(super) struct Keys {
    pub hostname: &'static str,
    pub machine_guid: &'static str,
    pub node_id: &'static str,
    pub node_index: &'static str,
    pub status: &'static str,
    pub agent_index: &'static str,
}

impl Keys {
    pub fn new(asked: &Asked) -> Self {
        if asked.has(O::LONG_JSON_KEYS) {
            Self {
                hostname: "hostname",
                machine_guid: "machine_guid",
                node_id: "node_id",
                node_index: "nodes_array_index",
                status: "status",
                agent_index: "agents_array_index",
            }
        } else {
            Self {
                hostname: "nm",
                machine_guid: "mg",
                node_id: "nd",
                node_index: "ni",
                status: "st",
                agent_index: "ai",
            }
        }
    }
}

pub(super) fn write(
    json: &mut JsonWriter,
    view: &AgentView,
    asked: &Asked,
    nodes: &[Arc<Host>],
    watch: Option<&Watch<'_>>,
) {
    let keys = Keys::new(asked);
    json.member_add_array("nodes");
    for (ni, host) in nodes.iter().enumerate() {
        if watch.is_some_and(|watch| !watch.more(json.as_bytes().len())) {
            break;
        }
        json.add_array_item_object();
        if asked.has(O::MCP) {
            write_for_model(json, host);
        } else {
            let node_id = host.node_id.load_full();
            json.member_add_string(keys.machine_guid, &*host.machine_guid_text);
            if let Some(id) = node_id {
                json.member_add_uuid(keys.node_id, Some(id.as_bytes()));
            }
            json.member_add_string(keys.hostname, &*host.info().hostname);
            json.member_add_uint64(keys.node_index, ni as u64);
            if asked.what.has_agents() && asked.what != What::NodeInstances {
                write_answered(json, &keys);
            }
        }
        if asked.what.has_node_info() {
            write_info(json, view, asked, host);
        }
        if asked.what == What::NodeInstances {
            json.member_add_array("instances");
            json.add_array_item_object();
            write_instance(json, view, asked, &keys, host);
            json.object_close();
            json.array_close();
        }
        json.object_close();
    }
    json.array_close();
}

/// The member that says who answered for a node, and how.
fn write_answered(json: &mut JsonWriter, keys: &Keys) {
    json.member_add_object(keys.status);
    json.member_add_uint64(keys.agent_index, 0);
    json.member_add_uint64("code", 200);
    json.member_add_string("msg", "");
    json.object_close();
}

fn write_for_model(json: &mut JsonWriter, host: &Host) {
    json.member_add_string("machine_guid", &*host.machine_guid_text);
    if let Some(id) = host.node_id.load_full() {
        json.member_add_uuid("node_id", Some(id.as_bytes()));
    }
    json.member_add_string("hostname", &*host.info().hostname);
    let relationship = if host.is_localhost {
        "localhost"
    } else if host.is_virtual() {
        "virtual"
    } else {
        "child"
    };
    json.member_add_string("relationship", relationship);
    json.member_add_boolean("connected", host.is_online());
}

fn write_info(json: &mut JsonWriter, view: &AgentView, asked: &Asked, host: &Arc<Host>) {
    let info = host.info();
    json.member_add_string("v", &*info.program_version);
    json.member_add_object("labels");
    host.labels().write_json(json);
    json.object_close();
    info.system.to_json_v2(json);
    let state = if host.is_online() {
        "reachable"
    } else {
        "stale"
    };
    json.member_add_string("state", state);
    if asked.what == What::Nodes {
        write_health(json, view.alerts.health(host));
        write_capabilities(json, view, host);
    } else {
        view.streams.write_path(host, json);
    }
}

fn write_health(json: &mut JsonWriter, health: HealthState) {
    json.member_add_object("health");
    let (status, alerts) = match health {
        HealthState::Disabled => ("disabled", None),
        HealthState::Initializing(alerts) => ("initializing", Some(alerts)),
        HealthState::Online(alerts) => ("online", Some(alerts)),
    };
    json.member_add_string("status", status);
    if let Some(alerts) = alerts {
        json.member_add_object("alerts");
        json.member_add_uint64("critical", alerts.critical);
        json.member_add_uint64("warning", alerts.warning);
        json.member_add_uint64("clear", alerts.clear);
        json.member_add_uint64("undefined", alerts.undefined);
        json.member_add_uint64("uninitialized", alerts.uninitialized);
        json.object_close();
    }
    json.object_close();
}

/// What the node can be asked to do. Cloud and the dashboard decide by it what to show.
pub(super) fn write_capabilities(json: &mut JsonWriter, view: &AgentView, host: &Arc<Host>) {
    // the versions are this agent's, whatever the node says about itself
    let agent = view
        .hosts
        .localhost()
        .map(|local| local.info().system.clone());
    let ml_version = agent.as_ref().is_some_and(|system| system.ml_capable);
    let mc_version = agent.as_ref().map_or(0, |system| system.mc_version);
    let has_functions = host.is_localhost
        || view
            .streams
            .source(host)
            .is_some_and(|link| link.capabilities.contains(&"FUNCTIONS"));
    let has_health = view.alerts.health(host) != HealthState::Disabled;
    let has_dyncfg = host.is_localhost || view.agent.dyncfg_available(host);
    let capabilities = [
        ("proto", 1, true),
        (
            "ml",
            u64::from(ml_version),
            view.ml.state(host).status != "disabled",
        ),
        ("mc", u64::try_from(mc_version).unwrap_or_default(), true),
        ("ctx", 1, true),
        ("funcs", u64::from(has_functions), has_functions),
        ("http_api_v2", 7, true),
        ("health", 2, has_health),
        ("req_cancel", 1, true),
        ("dyncfg", 2, has_dyncfg),
    ];
    json.member_add_array("capabilities");
    for (name, version, enabled) in capabilities {
        json.add_array_item_object();
        json.member_add_string("name", name);
        json.member_add_uint64("version", version);
        json.member_add_boolean("enabled", enabled);
        json.object_close();
    }
    json.array_close();
}

/// What this agent has of the node, how it gets it and what it does with it.
fn write_instance(
    json: &mut JsonWriter,
    view: &AgentView,
    asked: &Asked,
    keys: &Keys,
    host: &Arc<Host>,
) {
    let status = host.status(asked.now, view.agent.started());
    let rfc3339 = asked.has(O::RFC3339);
    write_answered(json, keys);

    json.member_add_object("db");
    let db = if status.is_database_online {
        "online"
    } else {
        "initializing"
    };
    json.member_add_string("status", db);
    json.member_add_string("liveness", if status.is_live { "live" } else { "stale" });
    json.member_add_string("mode", host.mode.name());
    json.member_add_time_t_formatted("first_time", status.first_time, rfc3339);
    json.member_add_time_t_formatted("last_time", status.last_time, rfc3339);
    json.member_add_uint64("metrics", status.data.metrics);
    json.member_add_uint64("instances", status.data.instances);
    json.member_add_uint64("contexts", status.data.contexts);
    json.object_close();

    write_ingest(json, view, asked, host, &status);
    write_sender(json, view, asked, host, &status);

    let ml = view.ml.state(host);
    json.member_add_object("ml");
    json.member_add_string("status", ml.status);
    json.member_add_string("type", ml.kind);
    if let Some(metrics) = view.ml.metrics(host) {
        json.member_add_object("metrics");
        json.member_add_uint64("anomalous", metrics.anomalous);
        json.member_add_uint64("normal", metrics.normal);
        json.member_add_uint64("trained", metrics.trained);
        json.member_add_uint64("pending", metrics.pending);
        json.member_add_uint64("silenced", metrics.silenced);
        json.object_close();
    }
    json.object_close();

    write_health(json, view.alerts.health(host));
    view.agent.write_functions(host, json);
    write_capabilities(json, view, host);
    json.member_add_object("dyncfg");
    let dyncfg = if view.agent.dyncfg_available(host) {
        "online"
    } else {
        "unavailable"
    };
    json.member_add_string("status", dyncfg);
    json.object_close();
}

fn write_replication(json: &mut JsonWriter, replicating: Replicating) {
    json.member_add_object("replication");
    json.member_add_boolean("in_progress", replicating.now > 0);
    json.member_add_double("completion", replicating.completion());
    json.member_add_uint64("instances", replicating.now.into());
    json.object_close();
}

fn write_link(json: &mut JsonWriter, link: &Link) {
    json.member_add_string("local", &link.local);
    json.member_add_string("remote", &link.remote);
    json.member_add_array("capabilities");
    for capability in &link.capabilities {
        json.add_array_item_string(capability);
    }
    json.array_close();
}

fn write_ingest(
    json: &mut JsonWriter,
    view: &AgentView,
    asked: &Asked,
    host: &Arc<Host>,
    status: &HostStatus,
) {
    json.member_add_object("ingest");
    let id = host.connections.load(std::sync::atomic::Ordering::Relaxed);
    json.member_add_uint64("id", id.into());
    json.member_add_int64("hops", status.hops.into());
    json.member_add_string("type", status.ingest_type.name());
    json.member_add_string("status", status.ingest.name());
    json.member_add_time_t_formatted("since", status.since, asked.has(O::RFC3339));
    json.member_add_time_t("age", asked.now - status.since);
    json.member_add_uint64("metrics", status.data.collected_metrics);
    json.member_add_uint64("instances", status.data.collected_instances);
    json.member_add_uint64("contexts", status.data.collected_contexts);
    if status.ingest_type == IngestType::Child {
        if status.ingest == IngestStatus::Offline
            && let Some(reason) = view.streams.offline_reason(host)
        {
            json.member_add_string("reason", reason);
        }
        if status.ingest == IngestStatus::Replicating {
            write_replication(json, status.data.receiving);
        }
        if matches!(
            status.ingest,
            IngestStatus::Replicating | IngestStatus::Online
        ) && let Some(source) = view.streams.source(host)
        {
            json.member_add_object("source");
            write_link(json, &source);
            json.object_close();
        }
    }
    json.object_close();
}

fn write_sender(
    json: &mut JsonWriter,
    view: &AgentView,
    asked: &Asked,
    host: &Arc<Host>,
    status: &HostStatus,
) {
    let Some(sender) = view.streams.sender(host) else {
        return;
    };
    json.member_add_object("stream");
    json.member_add_uint64("id", sender.id.into());
    json.member_add_int64("hops", sender.hops.into());
    json.member_add_string("status", sender.status);
    json.member_add_time_t_formatted("since", sender.since, asked.has(O::RFC3339));
    json.member_add_time_t("age", asked.now - sender.since);
    if let Some(reason) = sender.reason {
        json.member_add_string("reason", reason);
    }
    write_replication(json, status.data.sending);
    json.member_add_object("destination");
    write_link(json, &sender.link);
    json.member_add_object("traffic");
    json.member_add_boolean("compression", sender.compression);
    json.member_add_uint64("data", sender.data);
    json.member_add_uint64("metadata", sender.metadata);
    json.member_add_uint64("functions", sender.functions);
    json.member_add_uint64("replication", sender.replication);
    json.object_close();
    json.member_add_array("parents");
    view.streams.write_parents(host, json);
    json.array_close();
    view.streams.write_path(host, json);
    json.object_close();
    json.object_close();
}
