// SPDX-License-Identifier: GPL-3.0-or-later
//! `/api/v1/rules` and `/api/v1/alerts` as Prometheus has them, for Grafana and other programs that read them.
//!
//! What Prometheus does not have is in fields of its own: `level`, `noDataSince`, `unit`, `node` and `transitionId` of an alert;
//! `warning`, `critical`, `unit` and `interval` of a rule. Its `evaluationTime`, `match[]` and pages are not here.
use crate::published::{One, Published, Rule};
use go_std::time::write_rfc3339;
use netdata_alert_rules::{query::Labels, settings::Level};
use serde::{Serialize, Serializer};
use std::sync::Arc;

pub(crate) enum Endpoint {
    Rules,
    Alerts,
}

/// Texts of an alert or a rule, as a JSON object.
struct Map<'a>(&'a Labels);

impl Serialize for Map<'_> {
    fn serialize<S: Serializer>(&self, to: S) -> Result<S::Ok, S::Error> {
        to.collect_map(self.0.iter().map(|(name, value)| (name, value)))
    }
}

/// As in Prometheus, the largest of the alerts of a rule is that of the rule.
#[derive(Clone, Copy, Eq, Ord, PartialEq, PartialOrd, Serialize)]
#[serde(rename_all = "lowercase")]
enum State {
    /// It never ran.
    Unknown,
    Inactive,
    Pending,
    Firing,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct AlertJson<'a> {
    labels: Map<'a>,
    annotations: Map<'a>,
    state: State,
    #[serde(skip_serializing_if = "Option::is_none")]
    active_at: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    keep_firing_since: Option<String>,
    value: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    level: Option<&'static str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    no_data_since: Option<String>,
    #[serde(skip_serializing_if = "str::is_empty")]
    unit: &'a str,
    node: &'a str,
    #[serde(skip_serializing_if = "Option::is_none")]
    transition_id: Option<String>,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct RuleJson<'a> {
    state: State,
    name: &'a str,
    query: &'a str,
    duration: f64,
    keep_firing_for: f64,
    labels: Map<'a>,
    annotations: Map<'a>,
    /// Null when nobody wants them, as in Prometheus.
    alerts: Option<Vec<AlertJson<'a>>>,
    health: &'static str,
    #[serde(skip_serializing_if = "Option::is_none")]
    last_error: Option<&'a str>,
    last_evaluation: String,
    r#type: &'static str,
    #[serde(skip_serializing_if = "Option::is_none")]
    warning: Option<&'a str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    critical: Option<&'a str>,
    #[serde(skip_serializing_if = "str::is_empty")]
    unit: &'a str,
    #[serde(skip_serializing_if = "Option::is_none")]
    interval: Option<f64>,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct GroupJson<'a> {
    name: &'a str,
    file: &'a str,
    rules: Vec<RuleJson<'a>>,
    interval: f64,
    limit: usize,
    last_evaluation: String,
}

#[derive(Serialize)]
#[serde(rename_all = "lowercase")]
enum Data<'a> {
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
#[derive(Default)]
struct Filter {
    rules: Vec<String>,
    groups: Vec<String>,
    files: Vec<String>,
    without_alerts: bool,
    only_recordings: bool,
}

impl Filter {
    fn new(query: &str) -> Result<Self, String> {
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
                    filter.without_alerts = match &*value {
                        "1" | "t" | "T" | "true" | "TRUE" | "True" => true,
                        "" | "0" | "f" | "F" | "false" | "FALSE" | "False" => false,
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

/// The HTTP status and the JSON. `node`: only the alerts of that one.
pub(crate) fn respond(
    published: &Published,
    endpoint: &Endpoint,
    node: Option<&str>,
    query: &str,
) -> (u16, String) {
    let is_wanted = |one: &&Arc<One>| node.is_none_or(|node| one.shown.place.node == node);
    let data = match endpoint {
        Endpoint::Alerts => Ok(Data::Alerts(
            published
                .alerts()
                .filter(is_wanted)
                .filter_map(|one| alert(one))
                .collect(),
        )),
        Endpoint::Rules => Filter::new(query).map(|filter| {
            let names =
                |list: &[String], name: &str| list.is_empty() || list.iter().any(|one| one == name);
            let groups = published.groups.iter().filter(|group| {
                names(&filter.groups, &group.name) && names(&filter.files, &group.path)
            });
            let groups = groups.map(|group| {
                let rules = group.rules.iter();
                let rules = rules
                    .filter(|rule| !filter.only_recordings && names(&filter.rules, &rule.name));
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
        }),
    };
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

fn time(ms: i64) -> String {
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
    fn parameters() {
        let filter =
            Filter::new("type=Alert&rule_name%5B%5D=a+b&rule_name[]=c%26d&exclude_alerts=t&x=1")
                .expect("correct");
        assert_eq!(filter.rules, ["a b", "c&d"]);
        assert!(filter.without_alerts && !filter.only_recordings);
        for wrong in ["type=x", "exclude_alerts=maybe", "match[]=up"] {
            assert!(Filter::new(wrong).is_err(), "{wrong}");
        }
    }
}
