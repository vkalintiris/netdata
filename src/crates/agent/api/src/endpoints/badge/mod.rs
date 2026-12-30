// SPDX-License-Identifier: GPL-3.0-or-later
//! `/api/v1/badge.svg`: one number as a small picture, for pages of others.

mod svg;

use std::sync::Arc;

use nd_base::Seconds;
use nd_http::ContentType;
use nd_timegroup::TimeGrouping;

use crate::data::{AnswerOptions as _, Options};
use crate::names::{options, time_grouping};
use crate::{ApiError, Call, Caller, Operation, Params, Reply};

pub use svg::{Look, render};

/// What a badge asks for, and how it looks.
#[derive(Clone, Debug)]
pub struct BadgeRequest {
    /// The id or the name of the chart.
    pub chart: String,
    /// Patterns, each after a `|`. Empty for all.
    pub dimensions: String,
    /// `None` for the last collection.
    pub after: Option<Seconds>,
    pub before: Seconds,
    pub points: usize,
    pub grouping: TimeGrouping,
    pub grouping_options: Option<String>,
    pub options: Options,
    /// Show this alert instead of the chart.
    pub alarm: Option<String>,
    pub label: Option<String>,
    pub units: Option<String>,
    pub multiply: i64,
    pub divide: i64,
    pub refresh: Refresh,
    pub look: Look,
}

/// How often the browser should ask again.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Refresh {
    Never,
    /// As often as the value can change.
    Auto,
    Every(u32),
}

/// What there is to show.
#[derive(Clone, Debug, PartialEq)]
pub enum BadgeValue {
    ChartNotFound,
    AlarmNotFound,
    Chart {
        name: String,
        units: String,
        update_every: Seconds,
        /// All its dimensions are stored as rates.
        all_rates: bool,
        /// `None` when the data is too old, empty, or cannot be queried.
        value: Option<f64>,
        /// The query ran, and its window does not move with the time.
        fixed_window: bool,
    },
    Alarm {
        /// `None` when it has no value.
        value: Option<f64>,
        units: String,
        /// `CRITICAL`, `WARNING`, `CLEAR`, `UNDEFINED`, `UNINITIALIZED` or another.
        status: &'static str,
        every: Seconds,
    },
}

/// Finds the chart or the alert, and queries the value: that of the newest point.
pub trait BadgeSource: Send + Sync + 'static {
    fn value(&self, caller: &Caller<'_>, request: &BadgeRequest) -> Result<BadgeValue, ApiError>;
}

pub struct Badge(pub Arc<dyn BadgeSource>);

fn small(params: &Params, name: &str) -> Option<i32> {
    let value = params.int(name)?;
    Some(value.clamp(i32::MIN.into(), i32::MAX.into()) as i32)
}

impl BadgeRequest {
    pub fn parse(params: &Params) -> Result<Self, ApiError> {
        let mut dimensions = String::new();
        for value in params.all(&["dimension", "dim", "dimensions", "dims"]) {
            dimensions.push('|');
            dimensions.push_str(value);
        }
        let grouping = time_grouping(params.get("group"));
        let grouping_options = params.string("group_options");
        if grouping
            .check_options(grouping_options.as_deref().unwrap_or_default())
            .is_err()
        {
            return Err(ApiError::bad_request("Invalid time-group condition."));
        }
        let Some(chart) = params.string("chart") else {
            return Err(ApiError::bad_request(
                "No chart id is given at the request.",
            ));
        };
        let factor = |name| params.int(name).filter(|n| *n != 0).unwrap_or(1);
        let refresh = match params.get("refresh") {
            None => Refresh::Never,
            Some("auto") => Refresh::Auto,
            Some(_) => match small(params, "refresh").unwrap_or(0).unsigned_abs() {
                0 => Refresh::Never,
                every => Refresh::Every(every),
            },
        };
        let points = params.int("points").unwrap_or(1);
        Ok(Self {
            chart,
            dimensions,
            after: params.int("after"),
            before: params.int("before").unwrap_or(0),
            points: usize::try_from(points).unwrap_or(0),
            grouping,
            grouping_options,
            options: params
                .all(&["options"])
                .fold(Options::empty(), |all, list| all | options(list)),
            alarm: params.string("alarm"),
            label: params.string("label"),
            units: params.string("units"),
            multiply: factor("multiply"),
            divide: factor("divide"),
            refresh,
            look: Look {
                label_color: params.string("label_color"),
                value_color: params.string("value_color"),
                label_text_color: params.string("text_color_lbl"),
                value_text_color: params.string("text_color_val"),
                precision: params
                    .int("precision")
                    .and_then(|n| usize::try_from(n).ok()),
                scale: small(params, "scale").unwrap_or(100),
                widths: small(params, "fixed_width_lbl").zip(small(params, "fixed_width_val")),
            },
        })
    }

    /// The groupings that answer a question about the samples have units of their own.
    fn chart_units(&self, units: String, all_rates: bool) -> String {
        if self.options.contains(Options::PERCENTAGE) && !self.options.contains(Options::RAW) {
            return "%".into();
        }
        match self.grouping {
            TimeGrouping::Cv
            | TimeGrouping::PercentageOfSamples
            | TimeGrouping::PercentageOfTime => "%".into(),
            TimeGrouping::NumberOfFlaps => "flaps".into(),
            TimeGrouping::NumberOfTimes => "events".into(),
            // the sum of a rate is a volume
            TimeGrouping::Sum if all_rates => match units.strip_suffix("/s") {
                Some(volume) if !volume.is_empty() => volume.to_string(),
                _ => units,
            },
            _ => units,
        }
    }

    fn auto_refresh(&self, update_every: Seconds) -> Seconds {
        if self.options.contains(Options::UNALIGNED) {
            return update_every;
        }
        let after = self.after.unwrap_or(update_every.saturating_neg());
        self.before.saturating_sub(after).saturating_abs()
    }
}

fn status_color(status: &str) -> &'static str {
    match status {
        "CRITICAL" => "red",
        "WARNING" => "orange",
        "CLEAR" => "brightgreen",
        "UNDEFINED" => "lightgrey",
        _ => "grey",
    }
}

impl Operation for Badge {
    type Request = BadgeRequest;

    fn parse(&self, call: &Call<'_>) -> Result<BadgeRequest, ApiError> {
        BadgeRequest::parse(&call.params)
    }

    fn run(&self, caller: &Caller<'_>, req: &BadgeRequest) -> Result<Reply, ApiError> {
        let problem = |label| {
            let look = Look {
                scale: req.look.scale,
                ..Look::default()
            };
            Ok(Reply::new(
                ContentType::Svg,
                render(label, f64::NAN, "", &look),
            ))
        };
        let mut look = req.look.clone();
        let mut cacheable = false;
        let (value, label, units, auto) = match self.0.value(caller, req)? {
            BadgeValue::ChartNotFound => return problem("chart not found"),
            BadgeValue::AlarmNotFound => return problem("alarm not found"),
            BadgeValue::Alarm {
                value,
                units,
                status,
                every,
            } => {
                look.value_color
                    .get_or_insert_with(|| status_color(status).to_string());
                let label = req.alarm.as_deref().unwrap_or_default().replace('_', " ");
                cacheable = true;
                (value, label, units, Some(every))
            }
            BadgeValue::Chart {
                name,
                units,
                update_every,
                all_rates,
                value,
                fixed_window,
            } => {
                cacheable = fixed_window;
                let label = match req.dimensions.strip_prefix('|') {
                    Some(dimensions) => dimensions.to_string(),
                    None => name,
                };
                // without a value the next request should come at once
                let auto = value.map(|_| req.auto_refresh(update_every));
                (value, label, req.chart_units(units, all_rates), auto)
            }
        };
        let mut value = value.map_or(f64::NAN, |v| v * req.multiply as f64 / req.divide as f64);
        if req.options.contains(Options::DISPLAY_ABSOLUTE) {
            value = value.abs();
        }
        let label = req.label.as_deref().unwrap_or(&label);
        let units = req.units.as_deref().unwrap_or(&units);
        let mut reply = Reply::new(ContentType::Svg, render(label, value, units, &look));
        let refresh = match (req.refresh, auto) {
            (Refresh::Never, _) | (_, None) => 0,
            (Refresh::Auto, Some(auto)) => auto,
            (Refresh::Every(every), Some(_)) => every.into(),
        };
        if refresh > 0 {
            reply = reply
                .header("Refresh", &refresh.to_string())
                .cacheable(cacheable);
            reply.expires = caller.now.saturating_add(refresh);
        }
        Ok(reply)
    }
}
