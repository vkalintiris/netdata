// SPDX-License-Identifier: GPL-3.0-or-later
//! `agents`: who answered and, for `info`, what it is and has. C: `api_v2_contexts_agents.c`.

use std::time::Instant;

use nd_model::{Host, TierReport};
use nd_text::JsonWriter;

use super::node::write_capabilities;
use super::request::Asked;
use super::{AgentView, Timings, What};
use crate::Caller;
use crate::names::ContextsOptions as O;

pub(super) fn write(
    json: &mut JsonWriter,
    view: &AgentView,
    caller: &Caller<'_>,
    asked: &Asked,
    timings: &Timings,
) {
    let Some(local) = view.hosts.localhost() else {
        return;
    };
    // these keys stay short also with `long-json-keys`
    json.member_add_array("agents");
    json.add_array_item_object();
    json.member_add_string("mg", &*local.machine_guid_text);
    json.member_add_uuid(
        "nd",
        local.node_id.load_full().as_deref().map(|id| id.as_bytes()),
    );
    json.member_add_string("nm", &*local.info().hostname);
    json.member_add_time_t_formatted("now", asked.now, asked.has(O::RFC3339));
    json.member_add_uint64("ai", 0);
    if matches!(asked.what, What::Info | What::NodeInstances) {
        write_application(json, view, caller, asked, &local);
    }
    let now = Instant::now();
    json.member_add_object("timings");
    json.member_add_double("prep_ms", 0.0);
    json.member_add_double("query_ms", Timings::ms(timings.received, timings.walked));
    json.member_add_double("output_ms", Timings::ms(timings.walked, now));
    json.member_add_double("total_ms", Timings::ms(timings.received, now));
    json.member_add_double("cloud_ms", Timings::ms(timings.received, now));
    json.object_close();
    json.object_close();
    json.array_close();
}

fn write_application(
    json: &mut JsonWriter,
    view: &AgentView,
    caller: &Caller<'_>,
    asked: &Asked,
    local: &std::sync::Arc<Host>,
) {
    json.member_add_object("application");
    view.build.to_json(json, &local.info().system);
    json.object_close();
    view.cloud.write_status(json, caller.now);

    let counts = view.hosts.counts();
    let mut sending = 0;
    let mut archived = 0;
    for host in view.hosts.all() {
        sending += u64::from(
            view.streams
                .sender(&host)
                .is_some_and(|s| matches!(s.status, "online" | "replicating")),
        );
        archived += u64::from(!host.is_online());
    }
    json.member_add_object("nodes");
    json.member_add_uint64("total", counts.hosts as u64);
    json.member_add_uint64("receiving", counts.receiving as u64);
    json.member_add_uint64("sending", sending);
    json.member_add_uint64("archived", archived);
    json.object_close();
    for (key, collected, available) in [
        ("metrics", counts.collected_metrics, counts.metrics),
        ("instances", counts.collected_instances, counts.instances),
        ("contexts", counts.collected_contexts, counts.contexts),
    ] {
        json.member_add_object(key);
        json.member_add_uint64("collected", collected);
        json.member_add_uint64("available", available);
        if key == "contexts" {
            json.member_add_uint64("unique", view.contexts.unique_contexts() as u64);
        }
        json.object_close();
    }

    write_capabilities(json, view, local);
    json.member_add_object("api");
    json.member_add_uint64("version", 7);
    json.member_add_boolean("bearer_protection", view.bearer.is_protected());
    json.object_close();

    let rfc3339 = asked.has(O::RFC3339);
    json.member_add_array("db_size");
    for (tier, report) in view.hosts.retention_report(asked.now).iter().enumerate() {
        json.add_array_item_object();
        json.member_add_uint64("tier", tier as u64);
        let granularity = i64::try_from(report.granularity).unwrap_or(i64::MAX);
        let granularity = nd_text::duration::format(granularity, "s", false).unwrap_or_default();
        json.member_add_string("granularity", granularity);
        json.member_add_uint64("metrics", report.metrics);
        json.member_add_uint64("samples", report.samples);
        if report.disk_used != 0 || report.disk_max != 0 {
            json.member_add_uint64("disk_used", report.disk_used);
            json.member_add_uint64("disk_max", report.disk_max);
            let percent = (report.disk_percent * 100.0 + 0.5).floor() / 100.0;
            json.member_add_double("disk_percent", percent);
        }
        if report.retention != 0 {
            json.member_add_time_t_formatted("from", report.first_time, rfc3339);
            json.member_add_time_t_formatted("to", report.last_time, rfc3339);
            json.member_add_time_t("retention", report.retention);
            json.member_add_string("retention_human", TierReport::text(report.retention));
            if let Some(limits) = report.limits {
                // no limit of time is an empty text
                let requested = match limits.requested {
                    0 => String::new(),
                    s => nd_text::duration::format(s, "s", false).unwrap_or_default(),
                };
                json.member_add_time_t("requested_retention", limits.requested);
                json.member_add_string("requested_retention_human", requested);
                json.member_add_time_t("expected_retention", limits.expected);
                json.member_add_string(
                    "expected_retention_human",
                    TierReport::text(limits.expected),
                );
            }
        }
        json.object_close();
    }
    json.array_close();
}
