// SPDX-License-Identifier: GPL-3.0-or-later
//! What the answers about charts say of their alerts: each time one member of an object that somebody else writes.

use rustc_hash::FxHashMap;

use super::{Place, Sink};
use crate::engine::{Explained, Status};
use crate::json::Json;

/// An alert of the chart.
pub struct Alert<'a> {
    pub name: &'a [u8],
    pub units: &'a [u8],
    /// Every how many seconds it is evaluated.
    pub every: i32,
    pub status: i32,
    pub value: f64,
}

/// `alarms` of a chart in the version 1.
pub fn alarms<'a, 'b>(
    alerts: impl Iterator<Item = Alert<'b>>,
    place: Place,
    sink: &'a mut Sink<'a>,
) {
    let mut json = Json::inside(place, sink);
    json.open("alarms", b'{');
    for alert in alerts {
        json.open(alert.name, b'{');
        json.text("id", alert.name);
        json.text("status", Status::name_of(alert.status));
        json.text("units", alert.units);
        json.integer("duration", alert.every);
        json.close(b'}');
    }
    json.close(b'}');
    json.end_members();
}

/// `alerts` of an instance in the details of a query.
pub fn details<'a, 'b>(
    alerts: impl Iterator<Item = Alert<'b>>,
    has_long_names: bool,
    place: Place,
    sink: &'a mut Sink<'a>,
) {
    let [status, value, units] = if has_long_names {
        ["status", "value", "units"]
    } else {
        ["st", "vl", "un"]
    };
    let mut json = Json::inside(place, sink);
    json.open("alerts", b'{');
    for alert in alerts {
        json.open(alert.name, b'{');
        json.text(status, Status::name_of(alert.status));
        json.number(value, alert.value);
        json.text(units, alert.units);
        json.close(b'}');
    }
    json.close(b'}');
    json.end_members();
}

/// An alert of any chart of the node, as a variable for the alerts of one of them.
pub struct Variable {
    pub value: f64,
    pub chart: Box<[u8]>,
    pub context: Box<[u8]>,
    /// How many labels both charts have in common.
    pub score: usize,
}

/// The variables that a chart has from the alerts of its node: of those with the same name the one with the highest score, and of
/// equal ones the first.
#[derive(Default)]
pub struct Variables<'a> {
    by_name: FxHashMap<&'a [u8], usize>,
    /// In the order in which the names came.
    all: Vec<(&'a [u8], Variable)>,
}

impl<'a> Variables<'a> {
    pub fn add(&mut self, name: &'a [u8], variable: Variable) {
        let next = self.all.len();
        let place = *self.by_name.entry(name).or_insert(next);
        if place == next {
            self.all.push((name, variable));
        } else if variable.score > self.all[place].1.score {
            self.all[place].1 = variable;
        }
    }

    /// `alerts` in the variables of a chart.
    pub fn write<'b>(self, place: Place, sink: &'b mut Sink<'b>) {
        let mut json = Json::inside(place, sink);
        json.open("alerts", b'{');
        for (name, variable) in self.all {
            json.open(name, b'{');
            json.number("value", variable.value);
            json.text("instance", &variable.chart);
            json.text("context", &variable.context);
            json.unsigned("score", variable.score as u64);
            json.close(b'}');
        }
        json.close(b'}');
        json.end_members();
    }
}

/// What a name stands for in the expressions of an alert. `None`: nothing.
pub fn explained<'a>(explained: Option<&Explained>, place: Place, sink: &'a mut Sink<'a>) {
    let mut json = Json::inside(place, sink);
    json.boolean("found", explained.is_some());
    if let Some(Explained {
        resolved,
        chart,
        candidates,
    }) = explained
    {
        json.number("value", resolved.value);
        json.open("source", b'{');
        json.text("description", resolved.source);
        json.text("instance", &chart.id);
        json.text("context", &chart.context);
        json.unsigned("candidates", *candidates as u64);
        json.close(b'}');
    }
    json.end_members();
}

#[cfg(test)]
mod tests {
    use super::*;

    const PLACE: Place = Place {
        depth: 1,
        has_members: true,
        has_lines: false,
    };

    fn text(write: impl FnOnce(&mut Sink<'_>)) -> String {
        let mut text = Vec::new();
        write(&mut |piece| text.extend_from_slice(piece));
        String::from_utf8(text).expect("a text")
    }

    #[test]
    fn of_a_chart() {
        let alert = |name, status| Alert {
            name,
            units: b"\"",
            every: 5,
            status,
            value: 0.5,
        };
        let alerts = || [alert(b"a", 0), alert(b"b\"", 1)].into_iter();
        assert_eq!(
            text(|sink| alarms(alerts(), PLACE, &mut |piece| sink(piece))),
            r#","alarms":{"a":{"id":"a","status":"UNINITIALIZED","units":"\"","duration":5},"b\"":{"id":"b\"","status":"CLEAR","units":"\"","duration":5}}"#
        );
        assert_eq!(
            text(|sink| details(alerts(), false, PLACE, &mut |piece| sink(piece))),
            r#","alerts":{"a":{"st":"UNINITIALIZED","vl":0.5,"un":"\""},"b\"":{"st":"CLEAR","vl":0.5,"un":"\""}}"#
        );
        assert_eq!(
            text(|sink| details(alerts().take(0), true, PLACE, &mut |piece| sink(piece))),
            r#","alerts":{}"#
        );
    }

    #[test]
    fn the_first_of_the_best() {
        let mut variables = Variables::default();
        for (name, value, score) in [
            (&b"a"[..], 1.0, 1),
            (b"b", 2.0, 0),
            (b"a", 3.0, 2),
            (b"a", 4.0, 2),
            (b"b", f64::NAN, 0),
        ] {
            let variable = Variable {
                value,
                chart: b"c".to_vec().into(),
                context: b"d".to_vec().into(),
                score,
            };
            variables.add(name, variable);
        }
        assert_eq!(
            text(|sink| variables.write(PLACE, &mut |piece| sink(piece))),
            r#","alerts":{"a":{"value":3,"instance":"c","context":"d","score":2},"b":{"value":2,"instance":"c","context":"d","score":0}}"#
        );
    }
}
