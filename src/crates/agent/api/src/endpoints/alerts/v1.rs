// SPDX-License-Identifier: GPL-3.0-or-later
//! `alarms`, `alarms_values`, `alarm_log`, `alarm_count`, `alarm_variables` and `variable`: the alerts of one node.
//! C: `api_v1_alarms.c`.

use std::sync::Arc;

use nd_health::{Counted, Health};
use nd_http::{ContentType, html_escape};
use nd_model::{Chart, Collected, Dimension, Host};
use nd_text::JsonWriter;
use nd_text::number::str2ul;
use netdata_health_engine::answers::{Place, Sink};
use netdata_health_engine::engine::Status;

use crate::endpoints::describe::AgentView;
use crate::endpoints::pretty;
use crate::{ApiError, Call, Handler, Reply, Watch};

#[derive(Clone, Copy)]
pub(super) enum Command {
    Alarms,
    Values,
    Log,
    Count,
    Variables,
    Variable,
}

pub(super) struct V1 {
    pub command: Command,
    pub health: Arc<Health>,
    pub view: Arc<AgentView>,
}

/// Where health writes the members of an object that this file began.
const MEMBERS: Place = Place {
    depth: 1,
    has_members: true,
    has_lines: true,
};

/// Adds to `text` what `write` gives to its sink, for as long as `watch` lets the answer grow.
pub(super) fn written(
    watch: &Watch<'_>,
    mut text: Vec<u8>,
    write: impl for<'a> FnOnce(&'a mut Sink<'a>),
) -> Vec<u8> {
    write(&mut |piece: &[u8]| {
        if watch.more(text.len()) {
            text.extend_from_slice(piece);
        }
    });
    text
}

/// An object that begins as `json` and ends with the members that `write` adds.
fn ended_by(
    watch: &Watch<'_>,
    json: JsonWriter,
    write: impl for<'a> FnOnce(&'a mut Sink<'a>),
) -> Vec<u8> {
    let mut text = written(watch, json.into_bytes(), write);
    text.extend_from_slice(b"\n}\n");
    text
}

/// The chart that `chart=` names, by its id or its name.
fn chart_of(host: &Host, chart: &str, now: i64) -> Result<Arc<Chart>, ApiError> {
    host.find_chart(chart, now).ok_or_else(|| {
        let chart = html_escape(chart);
        ApiError::not_found(format!("Chart is not found: {chart}"))
    })
}

impl Handler for V1 {
    fn handle(&self, call: &Call<'_>) -> Result<Reply, ApiError> {
        let host = self
            .view
            .hosts
            .by_guid(&call.caller.host.machine_guid)
            .ok_or_else(|| ApiError::not_found("Host is not found"))?;
        match self.command {
            Command::Alarms => self.alarms(call, &host, false),
            Command::Values => self.alarms(call, &host, true),
            Command::Log => self.log(call, &host),
            Command::Count => Ok(self.count(call, &host)),
            Command::Variables => self.variables(call, &host),
            Command::Variable => self.variable(call, &host),
        }
    }
}

impl V1 {
    fn alarms(
        &self,
        call: &Call<'_>,
        host: &Host,
        has_only_values: bool,
    ) -> Result<Reply, ApiError> {
        // words without a value, which `Params` drops
        let query = &call.request.query;
        let words = query.strip_prefix('?').unwrap_or(query).split('&');
        let is_all = words.fold(false, |is_all, word| match word {
            "all" | "all=true" => true,
            "active" | "active=true" => false,
            _ => is_all,
        });
        let watch = Watch::new(&call.caller);
        let body = written(&watch, Vec::new(), |sink| {
            self.health.alarms(host, is_all, has_only_values, sink);
        });
        watch.finish(Reply::json(body))
    }

    fn log(&self, call: &Call<'_>, host: &Host) -> Result<Reply, ApiError> {
        let after = call.params.get("after");
        let after = after.map_or(0, |after| str2ul(after.as_bytes()));
        let chart = call.params.get("chart").unwrap_or_default();
        let mut answered = Ok(());
        let watch = Watch::new(&call.caller);
        let body = written(&watch, Vec::new(), |sink| {
            answered = self
                .health
                .alarm_log(host, after.cast_signed(), chart.as_bytes(), sink);
        });
        match answered {
            Ok(()) => watch.finish(Reply::json(body)),
            Err(_) => Err(ApiError::new(500, "Failed to execute SQL query.")),
        }
    }

    fn count(&self, call: &Call<'_>, host: &Host) -> Reply {
        let mut counted = Counted::Raised;
        let mut contexts = String::new();
        for (name, value) in call.params.iter() {
            match name {
                "status" => {
                    counted = match value.to_ascii_uppercase().as_str() {
                        "CRITICAL" => Counted::With(Status::Critical),
                        "WARNING" => Counted::With(Status::Warning),
                        "UNINITIALIZED" => Counted::With(Status::Uninitialized),
                        "UNDEFINED" => Counted::With(Status::Undefined),
                        "REMOVED" => Counted::With(Status::Removed),
                        "CLEAR" => Counted::With(Status::Clear),
                        _ => counted,
                    }
                }
                "context" | "ctx" => {
                    contexts.push('|');
                    contexts.push_str(value);
                }
                _ => {}
            }
        }
        let count = self.health.count_alarms(host, counted, contexts.as_bytes());
        Reply::json(format!("[{count}]\n"))
    }

    fn variable(&self, call: &Call<'_>, host: &Host) -> Result<Reply, ApiError> {
        let (Some(chart), Some(variable)) = (call.params.get("chart"), call.params.get("variable"))
        else {
            return Err(ApiError::bad_request(
                "A chart= and a variable= are required.",
            ));
        };
        let chart = chart_of(host, chart, call.caller.now)?;
        let mut json = pretty();
        json.member_add_string("variable", variable);
        json.member_add_string("instance", &*chart.id);
        json.member_add_string("context", &*chart.info().context);
        let watch = Watch::new(&call.caller);
        let body = ended_by(&watch, json, |sink| {
            self.health
                .write_explained(&chart, variable.as_bytes(), MEMBERS, sink);
        });
        watch.finish(Reply::json(body))
    }

    fn variables(&self, call: &Call<'_>, host: &Host) -> Result<Reply, ApiError> {
        let Some(chart) = call.params.get("chart") else {
            return Ok(Reply::new(
                ContentType::TextPlain,
                "No chart id is given at the request.",
            )
            .code(400));
        };
        let chart = chart_of(host, chart, call.caller.now)?;
        let json = describe_variables(host, &chart, call.caller.now);
        let watch = Watch::new(&call.caller);
        let body = ended_by(&watch, json, |sink| {
            self.health.write_variables(&chart, MEMBERS, sink);
        });
        watch.finish(Reply::json(body))
    }
}

/// The names of a dimension that variables can have: its id, and its name when it is another.
fn names(dimension: &Dimension) -> impl Iterator<Item = String> {
    let id = dimension.id.to_string();
    let name = dimension.info().name.to_string();
    let other = (name != id).then_some(name);
    [Some(id), other].into_iter().flatten()
}

fn number_of(status: Status) -> f64 {
    f64::from(status as i8)
}

/// All that `alarm_variables` says before the alerts of the node.
fn describe_variables(host: &Host, chart: &Chart, now: i64) -> JsonWriter {
    let info = chart.info();
    let mut json = pretty();
    json.member_add_string("chart", &*chart.id);
    json.member_add_string("chart_name", &*info.name);
    json.member_add_string("chart_context", &*info.context);
    json.member_add_string("family", &*info.family);
    json.member_add_string("host", &*host.info().hostname);

    let now = now as f64;
    json.member_add_object("current_alert_values");
    for (name, value) in [
        ("this", f64::NAN),
        ("after", now - 1.0),
        ("before", now),
        ("now", now),
        ("status", number_of(Status::Removed)),
        ("REMOVED", number_of(Status::Removed)),
        ("UNDEFINED", number_of(Status::Undefined)),
        ("UNINITIALIZED", number_of(Status::Uninitialized)),
        ("CLEAR", number_of(Status::Clear)),
        ("WARNING", number_of(Status::Warning)),
        ("CRITICAL", number_of(Status::Critical)),
        ("green", f64::NAN),
        ("red", f64::NAN),
    ] {
        json.member_add_double(name, value);
    }
    json.object_close();

    let dimensions = chart.dimensions();
    json.member_add_object("dimensions_last_stored_values");
    for dimension in &dimensions {
        for name in names(dimension) {
            json.member_add_double(name, dimension.latest.stored());
        }
    }
    json.object_close();

    json.member_add_object("dimensions_last_collected_values");
    for dimension in &dimensions {
        for name in names(dimension) {
            let name = format!("{name}_raw");
            match dimension.latest.collected() {
                Collected::Integer(value) => json.member_add_int64(name, value),
                Collected::Float(value) => json.member_add_double(name, value),
            }
        }
    }
    json.object_close();

    json.member_add_object("dimensions_last_collected_time");
    for dimension in &dimensions {
        let seconds = dimension.latest.collected_time() / 1_000_000;
        for name in names(dimension) {
            let name = format!("{name}_last_collected_t");
            json.member_add_int64(name, seconds.cast_signed());
        }
    }
    json.object_close();

    let collected = chart.lock_collection().last_collected / 1_000_000;
    json.member_add_object("chart_variables");
    json.member_add_int64("update_every", chart.update_every().into());
    json.member_add_uint64("last_collected_t", collected);
    for (name, value) in chart.variables.all() {
        json.member_add_double(&*name, value);
    }
    json.object_close();

    json.member_add_object("host_variables");
    for (name, value) in host.variables.all() {
        json.member_add_double(&*name, value);
    }
    json.object_close();
    json
}
