// SPDX-License-Identifier: GPL-3.0-or-later
// From netdata-alerts/src/prometheus.rs at 5e09cda807. Changed: the results have types that others can read, and are
// made apart from writing them. `Endpoint` and the parameters are public.
//! `/api/v1/rules` and `/api/v1/alerts` as Prometheus has them, for Grafana and other programs that read them.
//!
//! What Prometheus does not have is in fields of its own: `level`, `noDataSince`, `unit`, `node` and `transitionId` of an alert;
//! `warning`, `critical`, `unit` and `interval` of a rule. Its `evaluationTime`, `match[]` and pages are not here.
use crate::published::{One, Published, Rule};
use go_std::time::write_rfc3339;
use netdata_alert_rules::{query::Labels, settings::Level};
use serde::{Serialize, Serializer};
use std::sync::Arc;

/// Which of the two addresses.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Endpoint {
    Rules,
    Alerts,
}

/// Texts of an alert or a rule, as a JSON object.
pub struct Map<'a>(pub &'a Labels);

impl Serialize for Map<'_> {
    fn serialize<S: Serializer>(&self, to: S) -> Result<S::Ok, S::Error> {
        to.collect_map(self.0.iter().map(|(name, value)| (name, value)))
    }
}

/// As in Prometheus, the largest of the alerts of a rule is that of the rule.
#[derive(Clone, Copy, Eq, Ord, PartialEq, PartialOrd, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum State {
    /// It never ran.
    Unknown,
    Inactive,
    Pending,
    Firing,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct AlertJson<'a> {
    pub labels: Map<'a>,
    pub annotations: Map<'a>,
    pub state: State,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub active_at: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub keep_firing_since: Option<String>,
    pub value: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub level: Option<&'static str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub no_data_since: Option<String>,
    #[serde(skip_serializing_if = "str::is_empty")]
    pub unit: &'a str,
    pub node: &'a str,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub transition_id: Option<String>,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct RuleJson<'a> {
    pub state: State,
    pub name: &'a str,
    pub query: &'a str,
    pub duration: f64,
    pub keep_firing_for: f64,
    pub labels: Map<'a>,
    pub annotations: Map<'a>,
    /// Null when nobody wants them, as in Prometheus.
    pub alerts: Option<Vec<AlertJson<'a>>>,
    pub health: &'static str,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub last_error: Option<&'a str>,
    pub last_evaluation: String,
    pub r#type: &'static str,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub warning: Option<&'a str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub critical: Option<&'a str>,
    #[serde(skip_serializing_if = "str::is_empty")]
    pub unit: &'a str,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub interval: Option<f64>,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct GroupJson<'a> {
    pub name: &'a str,
    pub file: &'a str,
    pub rules: Vec<RuleJson<'a>>,
    pub interval: f64,
    pub limit: usize,
    pub last_evaluation: String,
}

#[derive(Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Data<'a> {
    Groups(Vec<GroupJson<'a>>),
    Alerts(Vec<AlertJson<'a>>),
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase", tag = "status")]
enum Answer<'a> {
    #[serde(rename = "success")]
    Success { data: Data<'a> },
    #[serde(rename = "error", rename_all = "camelCase")]
    Error {
        error_type: &'static str,
        error: String,
    },
}

/// What the request asks for. Unknown parameters are ignored, as in Prometheus.
#[derive(Debug, Default)]
pub struct Filter {
    pub rules: Vec<String>,
    pub groups: Vec<String>,
    pub files: Vec<String>,
    pub without_alerts: bool,
    pub only_recordings: bool,
}

impl Filter {
    /// Of the parameters as they are in the URL. The error says which one is wrong.
    pub fn new(query: &str) -> Result<Self, String> {
        let mut filter = Self::default();
        for (name, value) in form_urlencoded::parse(query.as_bytes()) {
            let list = match &*name {
                "rule_name[]" => &mut filter.rules,
                "rule_group[]" => &mut filter.groups,
                "file[]" => &mut filter.files,
                "type" => {
                    filter.only_recordings = match &*value.to_lowercase() {
                        "" | "alert" => false,
                        "record" => true,
                        _ => return Err(wrong(&name, &format!("not supported value {value:?}"))),
                    };
                    continue;
                }
                "exclude_alerts" => {
                    filter.without_alerts = match &*value.to_lowercase() {
                        "1" | "t" | "true" => true,
                        "" | "0" | "f" | "false" => false,
                        _ => return Err(wrong(&name, &format!("{value:?} is not a boolean"))),
                    };
                    continue;
                }
                // To ignore it would show rules that nobody asked for.
                "match[]" => return Err(wrong(&name, "not supported here")),
                _ => continue,
            };
            list.push(value.into_owned());
        }
        Ok(filter)
    }
}

fn wrong(name: &str, problem: &str) -> String {
    format!("invalid parameter {name:?}: {problem}")
}

/// The data of `/api/v1/alerts`. `node`: only the alerts of that one.
pub(crate) fn alerts<'a>(published: &'a Published, node: Option<&str>) -> Data<'a> {
    let is_wanted = |one: &&Arc<One>| node.is_none_or(|node| one.shown.place.node == node);
    Data::Alerts(
        published
            .alerts()
            .filter(is_wanted)
            .filter_map(|one| alert(one))
            .collect(),
    )
}

/// The data of `/api/v1/rules`. `node`: only the alerts of that one.
pub(crate) fn rules<'a>(published: &'a Published, node: Option<&str>, filter: &Filter) -> Data<'a> {
    let is_wanted = |one: &&Arc<One>| node.is_none_or(|node| one.shown.place.node == node);
    let names = |list: &[String], name: &str| list.is_empty() || list.iter().any(|one| one == name);
    let groups = published
        .groups
        .iter()
        .filter(|group| names(&filter.groups, &group.name) && names(&filter.files, &group.path));
    let groups = groups.map(|group| {
        let rules = group.rules.iter();
        let rules =
            rules.filter(|rule| !filter.only_recordings && names(&filter.rules, &rule.name));
        let rules = rules.map(|one| {
            let alerts = one.alerts.iter().filter(is_wanted);
            let alerts = alerts.filter_map(|one| alert(one)).collect();
            rule(one, alerts, filter.without_alerts)
        });
        GroupJson {
            name: &group.name,
            file: &group.path,
            rules: rules.collect(),
            interval: seconds(group.interval_ms),
            limit: group.limit,
            last_evaluation: time_or_never(group.last_run_ms),
        }
    });
    Data::Groups(groups.filter(|group| !group.rules.is_empty()).collect())
}

/// Writes an answer: the HTTP status and the JSON. An error says what is wrong with the request.
pub fn write(data: Result<Data<'_>, String>) -> (u16, String) {
    let (status, answer) = match data {
        Ok(data) => (200, Answer::Success { data }),
        Err(error) => (
            400,
            Answer::Error {
                error_type: "bad_data",
                error,
            },
        ),
    };
    (
        status,
        serde_json::to_string(&answer).expect("the answer is JSON"),
    )
}

fn rule<'a>(rule: &'a Rule, alerts: Vec<AlertJson<'a>>, without_alerts: bool) -> RuleJson<'a> {
    let has_run = rule.last_run_ms.is_some();
    let states = alerts.iter().map(|alert| alert.state);
    let calm = if has_run {
        State::Inactive
    } else {
        State::Unknown
    };
    let [warning, critical] = rule.levels.each_ref().map(Option::as_deref);
    RuleJson {
        state: states.max().unwrap_or(calm),
        name: &rule.name,
        query: &rule.query,
        duration: seconds(rule.hold_ms),
        keep_firing_for: seconds(rule.keep_firing_ms),
        labels: Map(&rule.labels),
        annotations: Map(&rule.annotations),
        alerts: (!without_alerts).then_some(alerts),
        health: match (&rule.error, has_run) {
            (Some(_), _) => "err",
            (None, true) => "ok",
            (None, false) => "unknown",
        },
        last_error: rule.error.as_deref(),
        last_evaluation: time_or_never(rule.last_run_ms),
        r#type: "alerting",
        warning,
        critical,
        unit: &rule.unit,
        interval: rule.every_ms.map(seconds),
    }
}

/// None for one that is well, which Prometheus does not know as an alert.
fn alert(one: &One) -> Option<AlertJson<'_>> {
    let One { alert, shown, .. } = one;
    let (state, level) = match alert.told {
        Level::Clear if alert.is_pending() => (State::Pending, None),
        Level::Clear => return None,
        Level::Warning => (State::Firing, Some("warning")),
        Level::Critical => (State::Firing, Some("critical")),
    };
    let active_ms = alert.since_ms.into_iter().flatten().min();
    let active_ms = active_ms.or(alert.no_data_since_ms).or(alert.raised_ms);
    Some(AlertJson {
        labels: Map(&alert.labels),
        annotations: Map(&alert.annotations),
        state,
        active_at: active_ms.map(time),
        keep_firing_since: alert.calm_since_ms.map(time),
        value: exponential(alert.value.unwrap_or(f64::NAN)),
        level,
        no_data_since: alert.no_data_since_ms.map(time),
        unit: &alert.unit,
        node: &shown.place.node,
        transition_id: shown.transition.map(|_| shown.transition_uuid.to_string()),
    })
}

fn seconds(ms: i64) -> f64 {
    ms as f64 / 1000.0
}

pub(crate) fn time(ms: i64) -> String {
    let mut text = String::new();
    write_rfc3339(ms.div_euclid(1000), &mut text).expect("a string takes all texts");
    text
}

/// Go's time without a value.
fn time_or_never(ms: Option<i64>) -> String {
    ms.map_or_else(|| "0001-01-01T00:00:00Z".into(), time)
}

/// As Go's `FormatFloat(value, 'e', -1, 64)`.
fn exponential(value: f64) -> String {
    if value.is_nan() {
        return "NaN".into();
    }
    if value.is_infinite() {
        return if value > 0.0 { "+Inf" } else { "-Inf" }.into();
    }
    let text = format!("{value:e}");
    let (digits, exponent) = text.split_once('e').expect("a number has an exponent");
    let (sign, exponent) = match exponent.strip_prefix('-') {
        Some(exponent) => ('-', exponent),
        None => ('+', exponent),
    };
    format!("{digits}e{sign}{exponent:0>2}")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn values_as_go_writes_them() {
        let texts = [95.0, 0.0, -1.5, 1e-7, 1.25e100, f64::NAN, f64::NEG_INFINITY];
        let texts = texts.map(exponential);
        let wanted = [
            "9.5e+01",
            "0e+00",
            "-1.5e+00",
            "1e-07",
            "1.25e+100",
            "NaN",
            "-Inf",
        ];
        assert_eq!(texts, wanted);
    }

    #[test]
    fn the_parameters_are_read_and_wrong_ones_are_refused() {
        let filter =
            Filter::new("type=Alert&rule_name%5B%5D=a+b&rule_name[]=c%26d&exclude_alerts=tRuE&x=1")
                .expect("correct");
        assert_eq!(filter.rules, ["a b", "c&d"]);
        assert!(filter.without_alerts && !filter.only_recordings);
        for wrong in ["type=x", "exclude_alerts=maybe", "match[]=up"] {
            assert!(Filter::new(wrong).is_err(), "{wrong}");
        }
    }
}
