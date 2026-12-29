// SPDX-License-Identifier: GPL-3.0-or-later
// From netdata-alerts/src/published.rs at 5e09cda807.
//! The rules and the alerts as a run left them, copied for the threads that show them.
use crate::{
    definition::{self, text_of},
    files::Files,
    transition::Shown,
};
use netdata_alert_rules::{
    engine::{Alert, Engine},
    query::Labels,
    settings::Level,
};
use std::{
    collections::{BTreeSet, HashMap},
    sync::Arc,
};

#[derive(Default)]
pub(crate) struct Published {
    pub(crate) groups: Vec<Group>,
}

pub(crate) struct Group {
    pub(crate) path: String,
    pub(crate) name: String,
    pub(crate) interval_ms: i64,
    pub(crate) limit: usize,
    pub(crate) last_run_ms: Option<i64>,
    pub(crate) rules: Vec<Rule>,
}

/// A rule in the words of its file, without the overrides.
pub(crate) struct Rule {
    pub(crate) name: String,
    pub(crate) query: String,
    /// When each level is raised and ends. Both are None for an ordinary rule.
    pub(crate) levels: [Option<String>; 2],
    pub(crate) unit: String,
    /// Its own interval.
    pub(crate) every_ms: Option<i64>,
    pub(crate) hold_ms: i64,
    pub(crate) keep_firing_ms: i64,
    pub(crate) labels: Labels,
    pub(crate) annotations: Labels,
    pub(crate) last_run_ms: Option<i64>,
    pub(crate) error: Option<String>,
    pub(crate) alerts: Vec<Arc<One>>,
}

/// An alert, also one that is only pending.
pub(crate) struct One {
    pub(crate) alert: Alert,
    pub(crate) shown: Shown,
    /// See `interface::Alert`.
    pub(crate) summary_text: String,
    /// See `Origin::source`.
    pub(crate) source: String,
    pub(crate) recipient: String,
    pub(crate) notifies_clear: bool,
    has_levels: bool,
}

impl One {
    /// One that never ran, or an ordinary one that is not raised, is no alert for the dashboard.
    pub(crate) fn is_on_dashboard(&self) -> bool {
        self.shown.transition.is_some() && (self.alert.told > Level::Clear || self.has_levels)
    }
}

/// Why a rule does not run.
pub(crate) fn refusal(name: &str) -> String {
    format!(
        "the alert {name} does not run, because health.d has an alert with this name. Switch that one off, or take another name"
    )
}

impl Published {
    /// `engine` has all rules of `files` but the refused ones.
    pub(crate) fn new(
        files: &Files,
        engine: &Engine,
        refused: &BTreeSet<String>,
        shown: &HashMap<u32, Shown>,
        default_recipient: &str,
    ) -> Self {
        let groups = files
            .groups()
            .zip(engine.groups())
            .map(|((path, group), state)| {
                let mut states = state.rules.iter();
                let rules = group.rules.iter().map(|rule| {
                    let state = (!refused.contains(&rule.name))
                        .then(|| states.next())
                        .flatten();
                    let alerts = state.iter().flat_map(|state| state.alerts.values());
                    let one = |alert: &Alert| {
                        let settings = engine.settings(rule, alert);
                        let shown = shown.get(&alert.id)?;
                        Some(Arc::new(One {
                            alert: alert.clone(),
                            shown: shown.clone(),
                            source: shown.origin.source(),
                            summary_text: text_of(&rule.annotation_texts, "summary").to_owned(),
                            recipient: settings
                                .notify
                                .as_deref()
                                .unwrap_or(default_recipient)
                                .into(),
                            notifies_clear: settings.notify_clear,
                            has_levels: rule.settings.has_levels(),
                        }))
                    };
                    let levels = definition::levels(rule, &rule.settings);
                    Rule {
                        name: rule.name.clone(),
                        query: rule.query.text.clone(),
                        levels: levels.map(|level| level.filter(|_| rule.settings.has_levels())),
                        unit: rule.unit.clone(),
                        every_ms: rule.every_ms,
                        hold_ms: rule.settings.hold_ms,
                        keep_firing_ms: rule.settings.keep_firing_ms,
                        labels: rule.label_texts.clone(),
                        annotations: rule.annotation_texts.clone(),
                        last_run_ms: state.and_then(|state| state.last_run_ms),
                        error: match state {
                            Some(state) => state.error.clone(),
                            None => Some(refusal(&rule.name)),
                        },
                        alerts: alerts.filter_map(one).collect(),
                    }
                });
                Group {
                    path: path.display().to_string(),
                    name: group.name.clone(),
                    interval_ms: state.interval_ms,
                    limit: group.limit,
                    last_run_ms: state.last_run_ms,
                    rules: rules.collect(),
                }
            });
        Self {
            groups: groups.collect(),
        }
    }

    pub(crate) fn alerts(&self) -> impl Iterator<Item = &Arc<One>> {
        let rules = self.groups.iter().flat_map(|group| &group.rules);
        rules.flat_map(|rule| &rule.alerts)
    }
}
