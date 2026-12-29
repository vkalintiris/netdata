// SPDX-License-Identifier: GPL-3.0-or-later
//! When an alert is raised and when it ends: what a rule says, and what the user changed for some of its alerts.
use crate::{
    file::Rule,
    query::{Labels, Query},
};
use serde::{Deserialize, Serialize};
use std::{borrow::Cow, fmt};

#[derive(Clone, Copy, Debug, Default, Deserialize, Eq, Ord, PartialEq, PartialOrd, Serialize)]
pub enum Level {
    #[default]
    Clear,
    Warning,
    Critical,
}

/// Both levels that can be raised, and their place in arrays.
pub const RAISED: [Level; 2] = [Level::Warning, Level::Critical];

impl Level {
    pub fn name(self) -> &'static str {
        match self {
            Level::Clear => "clear",
            Level::Warning => "warning",
            Level::Critical => "critical",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Comparison {
    Above,
    AtLeast,
    Below,
    AtMost,
}

impl Comparison {
    pub const NAMES: [(&str, Self); 4] = [
        ("above", Self::Above),
        ("at_least", Self::AtLeast),
        ("below", Self::Below),
        ("at_most", Self::AtMost),
    ];

    pub fn name(self) -> &'static str {
        let named = Self::NAMES.iter().find(|named| named.1 == self);
        named.expect("each comparison has a name").0
    }

    pub fn upward(self) -> bool {
        matches!(self, Self::Above | Self::AtLeast)
    }

    fn holds(self, value: f64, limit: f64) -> bool {
        match self {
            Self::Above => value > limit,
            Self::AtLeast => value >= limit,
            Self::Below => value < limit,
            Self::AtMost => value <= limit,
        }
    }
}

/// When one level is raised, and when it ends.
#[derive(Clone, Debug)]
pub struct Limit {
    pub comparison: Comparison,
    pub limit: f64,
    /// The value at which the level ends. Without it the level ends as soon as the comparison is false.
    pub clear: Option<f64>,
    /// The level counts only while this gives a row for the alert that is not 0.
    pub when: Option<Query>,
}

impl Limit {
    pub fn raises(&self, value: f64) -> bool {
        self.comparison.holds(value, self.limit)
    }

    /// Whether a raised level stays.
    pub fn stays(&self, value: f64) -> bool {
        match self.clear {
            None => self.raises(value),
            Some(clear) if self.comparison.upward() => value > clear,
            Some(clear) => value < clear,
        }
    }

    pub fn check(&self) -> Result<(), String> {
        let (Some(clear), limit) = (self.clear, self.limit) else {
            return Ok(());
        };
        let (wrong, side) = match self.comparison.upward() {
            true => (clear > limit, "above"),
            false => (clear < limit, "below"),
        };
        match wrong {
            true => Err(format!(
                "clear is {clear}, which is {side} the limit of {limit}: the level would end while it is raised"
            )),
            false => Ok(()),
        }
    }
}

/// As in a file. The state of an alert has this text, to see whether the level is another one now.
impl fmt::Display for Limit {
    fn fmt(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(out, "{}: {}", self.comparison.name(), self.limit)?;
        if let Some(clear) = self.clear {
            write!(out, ", clear: {clear}")?;
        }
        if let Some(when) = &self.when {
            write!(out, ", when: {}", when.text)?;
        }
        Ok(())
    }
}

/// What missing data does to an alert with levels.
#[derive(Clone, Debug, Default, PartialEq)]
pub enum NoData {
    /// The level stays.
    #[default]
    Keep,
    /// As if the value were well.
    Clear,
    /// The level is at least this one after so many milliseconds; in the order of [`RAISED`].
    Raise([Option<i64>; 2]),
}

/// What can differ between the alerts of one rule.
#[derive(Clone, Debug)]
pub struct Settings {
    pub enabled: bool,
    /// In the order of [`RAISED`].
    pub limits: [Option<Limit>; 2],
    pub no_data: NoData,
    pub hold_ms: i64,
    pub keep_firing_ms: i64,
    pub notify: Option<String>,
    /// Whether the end of the alert is sent too.
    pub notify_clear: bool,
}

/// The fields of a level that an override has.
#[derive(Clone, Debug, Default)]
pub struct LimitChange {
    pub comparison: Option<(Comparison, f64)>,
    pub clear: Option<f64>,
    pub when: Option<Query>,
}

#[derive(Clone, Debug)]
pub enum LevelChange {
    Off,
    Change(LimitChange),
}

/// What the user changed: for all alerts of the rules with a name, or only for those with some labels.
#[derive(Clone, Debug)]
pub struct Override {
    pub alert: String,
    pub labels: Labels,
    pub enabled: Option<bool>,
    pub levels: [Option<LevelChange>; 2],
    pub no_data: Option<NoData>,
    pub hold_ms: Option<i64>,
    pub keep_firing_ms: Option<i64>,
    pub notify: Option<String>,
    pub notify_clear: Option<bool>,
}

impl Settings {
    /// Whether the alerts have levels. Else the rule is an ordinary one of Prometheus.
    pub fn has_levels(&self) -> bool {
        self.limits.iter().any(Option::is_some) || matches!(self.no_data, NoData::Raise(_))
    }

    /// An alert with levels takes a missing row for missing data. When it is only a comparison that is false, a raised alert
    /// would never end.
    pub fn check(&self, query: &Query) -> Result<(), String> {
        match self.has_levels() && self.no_data != NoData::Clear && query.drops_rows() {
            false => Ok(()),
            true => Err(
                "a part of expr has no row while it is false, which reads as missing data. Put the limit into warning or critical, \
                 other conditions into when, and count with sum(x == bool 0); or say no_data: clear"
                    .into(),
            ),
        }
    }
}

impl Override {
    /// As in Prometheus, a label without a text is one that is not there.
    fn is_for(&self, alert: &str, labels: &Labels) -> bool {
        let has = |wanted: &(String, String)| match wanted.1.is_empty() {
            true => labels.iter().all(|label| label.0 != wanted.0),
            false => labels.contains(wanted),
        };
        self.alert == alert && self.labels.iter().all(has)
    }

    /// Whether it is for all alerts with the name.
    pub fn is_general(&self) -> bool {
        self.labels.is_empty()
    }

    /// Whether the other one, later in a file, is never used because of this one. A general one hides only general ones: that
    /// for some labels comes on top of it.
    pub fn hides(&self, other: &Self) -> bool {
        self.alert == other.alert
            && self.is_general() == other.is_general()
            && self.labels.iter().all(|label| other.labels.contains(label))
    }

    /// The settings of an alert of the rule with this change on top. A level that does not fit is passed over, and the text says
    /// why. All else counts: an alert that the user switched off stays off when an update of the package changes its levels.
    pub fn apply(&self, rule: &Rule, settings: &Settings) -> (Settings, Option<String>) {
        let mut problem = None;
        let mut changed = settings.clone();
        for (index, level) in self.levels.iter().enumerate() {
            match level {
                None => {}
                Some(LevelChange::Off) => changed.limits[index] = None,
                Some(LevelChange::Change(change)) => {
                    let limit = change_limit(settings.limits[index].as_ref(), change)
                        .and_then(|limit| limit.check().map(|()| limit));
                    match limit {
                        Ok(limit) => changed.limits[index] = Some(limit),
                        Err(error) => {
                            problem.get_or_insert(format!("{}: {error}", RAISED[index].name()));
                        }
                    }
                }
            }
        }
        changed.no_data = self.no_data.clone().unwrap_or(changed.no_data);
        if let Err(error) = changed.check(&rule.query) {
            problem = Some(error);
            changed.no_data = settings.no_data.clone();
        }
        changed.enabled = self.enabled.unwrap_or(changed.enabled);
        if settings.has_levels() != changed.has_levels() {
            problem = Some(match changed.has_levels() {
                true => "the rule has no levels, so its condition is in `expr`".into(),
                false => "no level is left, so the alert is off; `enabled: false` says so".into(),
            });
            // The user switched off all that the rule has now.
            changed.enabled &= changed.has_levels();
            changed.limits = settings.limits.clone();
            changed.no_data = settings.no_data.clone();
        }
        changed.hold_ms = self.hold_ms.unwrap_or(changed.hold_ms);
        changed.keep_firing_ms = self.keep_firing_ms.unwrap_or(changed.keep_firing_ms);
        changed.notify = self.notify.clone().or(changed.notify);
        changed.notify_clear = self.notify_clear.unwrap_or(changed.notify_clear);
        (changed, problem)
    }
}

fn change_limit(limit: Option<&Limit>, change: &LimitChange) -> Result<Limit, String> {
    let known = limit.map(|limit| (limit.comparison, limit.limit));
    let Some((comparison, value)) = change.comparison.or(known) else {
        return Err(
            "the rule does not have this level, so it needs above, below, at_least or at_most"
                .into(),
        );
    };
    // The clear value of a limit in the other direction says nothing about this one.
    let same_side = limit.filter(|limit| limit.comparison.upward() == comparison.upward());
    Ok(Limit {
        comparison,
        limit: value,
        clear: change.clear.or(same_side.and_then(|limit| limit.clear)),
        when: change
            .when
            .clone()
            .or(limit.and_then(|limit| limit.when.clone())),
    })
}

/// What the user changed. A change for some labels comes on top of one for all alerts of a rule, and one of the dashboard on top
/// of one in a file.
#[derive(Clone, Debug, Default)]
pub struct Overrides {
    pub files: Vec<Override>,
    pub dashboard: Vec<Override>,
}

impl Overrides {
    /// The settings that all alerts of the rule start from: those of the rule, then the first general change in the files, then
    /// that of the dashboard. What does not fit is passed over, and the text says why.
    pub fn general<'a>(&self, rule: &'a Rule) -> (Cow<'a, Settings>, Option<String>) {
        let mut result = (Cow::Borrowed(&rule.settings), None);
        for source in [&self.files, &self.dashboard] {
            let general = source
                .iter()
                .filter(|change| change.is_general() && change.alert == rule.name);
            let (settings, problem) = with_first(rule, result.0, general);
            result = (settings, result.1.or(problem));
        }
        result
    }

    /// The settings of one alert: the general ones, then the first change that is for its labels.
    pub fn effective<'a>(
        &self,
        rule: &'a Rule,
        labels: &Labels,
    ) -> (Cow<'a, Settings>, Option<String>) {
        let (settings, problem) = self.general(rule);
        let own = self.dashboard.iter().chain(&self.files);
        let own = own.filter(|change| !change.is_general() && change.is_for(&rule.name, labels));
        let (settings, other) = with_first(rule, settings, own);
        (settings, problem.or(other))
    }

    /// What is wrong with them. That is no reason to stop the alerts: an update can change or rename one. A change must make
    /// sense for all rules with its name, or for one of them when it is only for some labels: the others may have none of these
    /// alerts.
    pub fn problems<'a>(&self, rules: impl Iterator<Item = &'a Rule> + Clone) -> Vec<String> {
        let problem = |change: &Override, is_in_file: bool| {
            // On top of what comes before it. There it does no harm that a change of the dashboard is in that already.
            let before = |rule: &'a Rule| match is_in_file && change.is_general() {
                true => Cow::Borrowed(&rule.settings),
                false => self.general(rule).0,
            };
            let named = rules.clone().filter(|rule| rule.name == change.alert);
            let results: Vec<_> = named
                .map(|rule| change.apply(rule, &before(rule)).1)
                .collect();
            let fits_one = results.iter().any(Option::is_none) && !change.is_general();
            let is_unknown = results.is_empty();
            let problem = match results.into_iter().flatten().next() {
                Some(error) if !fits_one => error,
                _ if is_unknown => "there is no such alert".into(),
                _ => return None,
            };
            Some(format!("the override of {}: {problem}", change.alert))
        };
        let files = self.files.iter().map(|change| problem(change, true));
        let dashboard = self.dashboard.iter().map(|change| problem(change, false));
        files.chain(dashboard).flatten().collect()
    }
}

/// With the first change.
fn with_first<'a, 'b>(
    rule: &Rule,
    settings: Cow<'a, Settings>,
    mut changes: impl Iterator<Item = &'b Override>,
) -> (Cow<'a, Settings>, Option<String>) {
    let Some(change) = changes.next() else {
        return (settings, None);
    };
    let (changed, problem) = change.apply(rule, &settings);
    let told = |error| format!("a part of an override of the alert is not used: {error}");
    (Cow::Owned(changed), problem.map(told))
}
