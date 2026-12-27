// SPDX-License-Identifier: GPL-3.0-or-later
//! `/api/v3/alert_config`, and `configurations` of `/api/v3/alert_transitions`: what a rule says.

use super::{Form, Place, Sink};
use crate::definition::Options;
use crate::json::Json;
use crate::number;

/// A rule as the database has it. `None` is NULL there.
#[derive(Default)]
pub struct Definition {
    pub id: [u8; 16],
    pub name: Option<Vec<u8>>,
    /// The context that a template is for. Without one, the rule is for the chart `chart`.
    pub context: Option<Vec<u8>>,
    pub chart: Option<Vec<u8>>,
    pub families: Option<Vec<u8>>,
    pub host_labels: Option<Vec<u8>>,
    pub chart_labels: Option<Vec<u8>>,
    pub units: Option<Vec<u8>>,
    pub every: i32,
    pub lookup: Lookup,
    pub calculation: Option<Vec<u8>>,
    pub green: Option<Vec<u8>>,
    pub red: Option<Vec<u8>>,
    pub warning: Option<Vec<u8>>,
    pub critical: Option<Vec<u8>>,
    pub exec: Option<Vec<u8>>,
    pub recipient: Option<Vec<u8>>,
    pub delay: Option<Vec<u8>>,
    pub repeat: Option<Vec<u8>>,
    pub options: Option<Vec<u8>>,
    pub class: Option<Vec<u8>>,
    pub component: Option<Vec<u8>>,
    pub kind: Option<Vec<u8>>,
    pub info: Option<Vec<u8>>,
    pub summary: Option<Vec<u8>>,
}

/// The query of a rule. There is none if `after` is 0.
#[derive(Default)]
pub struct Lookup {
    pub after: i32,
    pub before: i32,
    /// The three numbers stand for the names below.
    pub comparison: u8,
    pub dimension_group: u8,
    pub data_source: u8,
    /// Not finite if the condition is about something else than a number.
    pub operand: f64,
    /// The condition as it was written.
    pub condition: Option<Vec<u8>>,
    pub method: Option<Vec<u8>>,
    pub dimensions: Option<Vec<u8>>,
    pub options: u32,
}

// By the numbers that the database has. The first one also stands for a number that is unknown.
const COMPARISONS: [&str; 6] = ["=", "!=", ">", "<", ">=", "<="];
const DIMENSION_GROUPS: [&str; 5] = ["sum", "min", "max", "average", "min2max"];
const DATA_SOURCES: [&str; 3] = ["samples", "percentages", "anomalies"];

fn name_of(names: &[&'static str], number: u8) -> &'static str {
    names.get(usize::from(number)).unwrap_or(&names[0])
}

/// Writes the members of the answer of `/api/v3/alert_config`. `recipient` is for the rules that name none.
pub fn write<'a>(definition: &Definition, recipient: &[u8], place: Place, sink: &'a mut Sink<'a>) {
    let mut json = Json::inside(place, sink);
    definition.write(&mut json, recipient, Form::default());
    json.end_members();
}

impl Definition {
    pub(super) fn write(&self, json: &mut Json<'_>, recipient: &[u8], form: Form) {
        if !form.is_mcp {
            json.text_or_null("name", self.name.as_ref());
        }
        json.uuid_or_null("config_hash_id", self.id);

        json.open("selectors", b'{');
        let context = self.context.as_ref().filter(|context| !context.is_empty());
        let kind = if context.is_some() {
            "template"
        } else {
            "alarm"
        };
        json.text("type", kind);
        json.text_or_null("on", context.or(self.chart.as_ref()));
        json.text_or_null("families", self.families.as_ref());
        json.text_or_null("host_labels", self.host_labels.as_ref());
        json.text_or_null("chart_labels", self.chart_labels.as_ref());
        json.close(b'}');

        json.open("value", b'{');
        json.text_or_null("units", self.units.as_ref());
        json.unsigned("update_every", self.every as u64);
        if self.lookup.after != 0 || form.is_debug {
            self.lookup.write(json, form);
        }
        if self.calculation.is_some() || form.is_debug {
            json.text_or_null("calc", self.calculation.as_ref());
        }
        json.close(b'}');

        if self.warning.is_some() || self.critical.is_some() || form.is_debug {
            json.open("status", b'{');
            for (name, text) in [("green", &self.green), ("red", &self.red)] {
                let number = text.as_ref().map_or(f64::NAN, |text| number::read(text).0);
                if !form.is_mcp && (!number.is_nan() || form.is_debug) {
                    json.number(name, number);
                }
            }
            for (name, text) in [("warn", &self.warning), ("crit", &self.critical)] {
                if text.is_some() || form.is_debug {
                    json.text_or_null(name, text.as_ref());
                }
            }
            json.close(b'}');
        }

        json.open("notification", b'{');
        json.text("type", "agent");
        json.text_or_null("exec", self.exec.as_ref());
        json.text("to", self.recipient.as_deref().unwrap_or(recipient));
        json.text_or_null("delay", self.delay.as_ref());
        json.text_or_null("repeat", self.repeat.as_ref());
        json.text_or_null("options", self.options.as_ref());
        json.close(b'}');

        json.text_or_null("class", self.class.as_ref());
        json.text_or_null("component", self.component.as_ref());
        json.text_or_null("type", self.kind.as_ref());
        json.text_or_null("info", self.info.as_ref());
        json.text_or_null("summary", self.summary.as_ref());
    }
}

impl Lookup {
    fn write(&self, json: &mut Json<'_>, form: Form) {
        json.open("db", b'{');
        json.time("after", self.after.into(), form.is_rfc3339);
        json.time("before", self.before.into(), form.is_rfc3339);
        json.text(
            "time_group_condition",
            name_of(&COMPARISONS, self.comparison),
        );
        json.number("time_group_value", self.operand);
        // who reads the rule again takes the two members above only if this one is not there
        if let Some(condition) = &self.condition {
            json.text("time_group_options", condition);
        }
        json.text(
            "dims_group",
            name_of(&DIMENSION_GROUPS, self.dimension_group),
        );
        json.text("data_source", name_of(&DATA_SOURCES, self.data_source));
        json.text_or_null("method", self.method.as_ref());
        json.text_or_null("dimensions", self.dimensions.as_ref());
        json.texts("options", Options(self.options.into()).names());
        json.close(b'}');
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn text(definition: &Definition, form: Form) -> String {
        let place = Place {
            depth: 1,
            has_members: false,
            has_lines: false,
        };
        let mut text = Vec::new();
        let mut sink = |piece: &[u8]| text.extend_from_slice(piece);
        let mut json = Json::inside(place, &mut sink);
        definition.write(&mut json, b"admin", form);
        json.end_members();
        String::from_utf8(text).expect("it is a text")
    }

    #[test]
    fn texts() {
        let some = |text: &str| Some(text.into());
        let mut definition = Definition {
            context: some(""),
            chart: some("chart"),
            units: some(""),
            every: -1,
            green: some("5x"),
            red: some("nan"),
            critical: some("$this > 1"),
            lookup: Lookup {
                after: -60,
                comparison: 9,
                dimension_group: 4,
                operand: f64::NAN,
                options: 1 << 15 | 1 << 2,
                ..Lookup::default()
            },
            ..Definition::default()
        };
        let end = r#""notification":{"type":"agent","exec":null,"to":"admin","delay":null,"repeat":null,"options":null},"class":null,"component":null,"type":null,"info":null,"summary":null"#;
        let selectors = r#""config_hash_id":null,"selectors":{"type":"alarm","on":"chart","families":null,"host_labels":null,"chart_labels":null}"#;
        let lookup = r#""db":{"after":-60,"before":0,"time_group_condition":"=","time_group_value":null,"dims_group":"min2max","data_source":"samples","method":null,"dimensions":null,"options":["absolute","unaligned"]}"#;
        let expected = format!(
            r#""name":null,{selectors},"value":{{"units":"","update_every":18446744073709551615,{lookup}}},"status":{{"green":5,"crit":"$this > 1"}},{end}"#
        );
        assert_eq!(text(&definition, Form::default()), expected);

        definition.lookup = Lookup::default();
        definition.critical = None;
        let expected = format!(
            r#"{selectors},"value":{{"units":"","update_every":18446744073709551615}},{end}"#
        );
        let form = Form {
            is_mcp: true,
            ..Form::default()
        };
        assert_eq!(text(&definition, form), expected);
    }
}
