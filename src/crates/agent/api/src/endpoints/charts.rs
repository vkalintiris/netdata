// SPDX-License-Identifier: GPL-3.0-or-later
//! `/api/v1/charts` and `/api/v1/chart`: the charts of a node, as the first dashboard and many scripts know them.
//! C: `charts2json.c`, `rrdset2json.c`.

use std::sync::Arc;

use nd_base::DbMode;
use nd_model::{Chart, Dimension, DimensionFlags, Host};
use nd_text::JsonWriter;

use super::describe::{AgentView, DaemonFacts};
use super::pretty;
use crate::{ApiError, Call, Caller, Operation, Reply, Watch};

/// What `charts` adds up.
#[derive(Default)]
struct Totals {
    charts: u64,
    dimensions: u64,
    /// An estimate of the memory of the charts: their structures, and the samples that the database keeps in it.
    bytes: u64,
}

fn host_of(view: &AgentView, caller: &Caller<'_>) -> Result<Arc<Host>, ApiError> {
    view.hosts
        .by_guid(&caller.host.machine_guid)
        .ok_or_else(|| ApiError::not_found("Host is not found"))
}

fn write_chart(
    json: &mut JsonWriter,
    view: &AgentView,
    host: &Host,
    chart: &Arc<Chart>,
    now: i64,
    totals: &mut Totals,
) {
    let info = chart.info();
    let update_every = i64::from(chart.update_every());
    let has = chart.retention(None, now);
    let (first, last) = has.map_or((0, 0), |r| (r.first, r.last));
    json.member_add_string("id", &*chart.id);
    json.member_add_string("name", &*info.name);
    json.member_add_string("type", &*chart.type_id);
    json.member_add_string("family", &*info.family);
    json.member_add_string("context", &*info.context);
    // `concat` allocates once, `format!` grows: this is done for every chart
    json.member_add_string("title", [&*info.title, " (", &info.name, ")"].concat());
    json.member_add_int64("priority", info.priority.into());
    json.member_add_string("plugin", &*info.plugin);
    json.member_add_string("module", &*info.module);
    json.member_add_string("units", &*info.units);
    json.member_add_string("data_url", ["/api/v1/data?chart=", &info.name].concat());
    json.member_add_string("chart_type", info.chart_type.name());
    json.member_add_int64("duration", last - first + update_every);
    json.member_add_int64("first_entry", first);
    json.member_add_int64("last_entry", last);
    json.member_add_int64("update_every", update_every);

    let sample_bytes = if host.mode == DbMode::DbEngine {
        0
    } else {
        u64::from(host.history) * 4
    };
    let dimension_bytes = size_of::<Dimension>() as u64 + sample_bytes;
    totals.bytes += size_of::<Chart>() as u64;
    json.member_add_object("dimensions");
    for dimension in chart.dimensions() {
        let of = dimension.info();
        if of.hidden || dimension.flags().contains(DimensionFlags::OBSOLETE) {
            continue;
        }
        json.member_add_object(&*dimension.id);
        json.member_add_string("name", &*of.name);
        json.object_close();
        totals.dimensions += 1;
        totals.bytes += dimension_bytes;
    }
    json.object_close();

    json.member_add_object("chart_variables");
    for (name, value) in chart.variables.all() {
        json.member_add_double(&*name, value);
    }
    json.object_close();

    // thresholds that charts no longer have
    json.member_add_double("green", f64::NAN);
    json.member_add_double("red", f64::NAN);
    view.alerts.write_chart_alarms(chart, json);

    json.member_add_object("chart_labels");
    chart.labels().write_json(json);
    json.object_close();
    json.member_add_object("functions");
    view.agent.write_chart_functions(chart, json);
    json.object_close();
}

pub struct ChartsV1 {
    pub view: Arc<AgentView>,
    pub daemon: Arc<dyn DaemonFacts>,
}

impl Operation for ChartsV1 {
    type Request = ();

    fn parse(&self, _: &Call<'_>) -> Result<(), ApiError> {
        Ok(())
    }

    fn run(&self, caller: &Caller<'_>, (): &()) -> Result<Reply, ApiError> {
        let view = &self.view;
        let host = host_of(view, caller)?;
        let info = host.info();
        let mut json = pretty();
        json.member_add_string("hostname", &*info.hostname);
        json.member_add_string("version", &*info.program_version);
        json.member_add_string("release_channel", self.daemon.release_channel());
        json.member_add_string("os", &*info.os);
        json.member_add_string("timezone", &*info.timezone);
        json.member_add_int64("update_every", info.update_every.into());
        json.member_add_int64("history", host.history.into());
        json.member_add_string("memory_mode", host.mode.name());
        json.member_add_string("custom_info", self.daemon.custom_info());

        let watch = Watch::new(caller);
        let mut totals = Totals::default();
        json.member_add_object("charts");
        for chart in host.charts() {
            if !chart.is_available_for_viewers() {
                continue;
            }
            if !watch.more(json.as_bytes().len()) {
                break;
            }
            json.member_add_object(&*chart.id);
            write_chart(&mut json, view, &host, &chart, caller.now, &mut totals);
            json.object_close();
            chart.touch_accessed(caller.now);
            totals.charts += 1;
        }
        json.object_close();

        let n = view.alerts.of_health_d(&host);
        let alarms = n.critical + n.warning + n.clear + n.undefined + n.uninitialized;
        let hosts = view.hosts.all();
        json.member_add_int64("charts_count", totals.charts as i64);
        json.member_add_int64("dimensions_count", totals.dimensions as i64);
        json.member_add_int64("alarms_count", alarms as i64);
        json.member_add_int64("rrd_memory_bytes", totals.bytes as i64);
        json.member_add_int64("hosts_count", hosts.len() as i64);
        json.member_add_array("hosts");
        for host in &hosts {
            json.add_array_item_object();
            json.member_add_string("hostname", &*host.info().hostname);
            json.object_close();
        }
        json.array_close();
        watch.finish(Reply::json(json.finalize()))
    }
}

pub struct ChartV1(pub Arc<AgentView>);

impl Operation for ChartV1 {
    /// The id or the name of a chart.
    type Request = String;

    fn parse(&self, call: &Call<'_>) -> Result<String, ApiError> {
        call.params
            .string("chart")
            .ok_or_else(|| ApiError::bad_request("No chart id is given at the request."))
    }

    fn run(&self, caller: &Caller<'_>, id: &String) -> Result<Reply, ApiError> {
        let host = host_of(&self.0, caller)?;
        let Some(chart) = host.find_chart(id, caller.now) else {
            let text = format!("Chart is not found: {}", nd_http::html_escape(id));
            return Err(ApiError::not_found(text));
        };
        let mut json = pretty();
        chart.touch_accessed(caller.now);
        write_chart(
            &mut json,
            &self.0,
            &host,
            &chart,
            caller.now,
            &mut Totals::default(),
        );
        Ok(Reply::json(json.finalize()))
    }
}
