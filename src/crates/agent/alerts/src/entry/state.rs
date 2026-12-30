// SPDX-License-Identifier: GPL-3.0-or-later
// From netdata-alerts/src/entry.rs at 5e09cda807.
//! The engine and what is known beside it, which only one run or load changes at a time.

use super::{tell_problem, world::World};
use crate::{
    Daemon,
    cloud::Cloud,
    config::{Changes, DEFAULT_INTERVAL_MS},
    definition::Definition,
    files::Files,
    mail::Mails,
    place::{self, Place},
    post::{Raised, Script},
    published::{Published, refusal},
    slow,
    store::{News, State as Stored, Store},
    transition::{Origin, Shown},
};
use netdata_alert_rules::{
    engine::{Alert, Described, Engine, Message, Saved},
    file::Rule,
    settings::Level,
};
use std::{
    cmp::Reverse,
    collections::{BTreeMap, BTreeSet, HashMap, HashSet},
    panic::{AssertUnwindSafe, catch_unwind},
    path::Path,
    sync::Arc,
};

pub(super) struct State {
    pub(super) files: Files,
    pub(super) engine: Engine,
    pub(super) store: Store,
    pub(super) mails: Mails<Script<'static>>,
    /// The rules that do not run, because an alert of `health.d` has their name.
    pub(super) refused: BTreeSet<String>,
    /// What is known of each alert besides its state, by its number.
    pub(super) shown: HashMap<u32, Shown>,
    /// The problems of the rules, as they were told.
    pub(super) problems: BTreeSet<String>,
    /// The rules are other ones than at the last run.
    pub(super) has_new_rules: bool,
    /// The last error of each rule whose query runs apart, for the runs that have no new answer.
    pub(super) errors: HashMap<slow::Reader, String>,
    /// By the number of an alert whose value is of a query that ran apart: the run that judged it, and when it was asked.
    pub(super) asked: HashMap<u32, (i64, i64)>,
    /// The changes of the dashboard that are in use, without their rules, which are in `files`.
    pub(super) changes: Changes,
    /// The alerts as the last run left them.
    pub(super) published: Arc<Published>,
    pub(super) cloud: Cloud,
    /// The raised alerts after the last run, which each message lists.
    pub(super) raised: Raised,
    /// Since when, by the uptime, the database cannot be read. Nothing runs and nothing is stored meanwhile.
    pub(super) unread_since: Option<u64>,
    /// The end of the daemon stopped a run halfway: the engine is not to be stored.
    pub(super) is_interrupted: bool,
    /// Rules that panicked, by name and query, and do not run now.
    pub(super) defective: BTreeSet<(String, String)>,
    /// How often each panicked since the files were loaded, and from which uptime it is tried again.
    pub(super) panics: BTreeMap<(String, String), (u32, u64)>,
    /// What the database had, while the dynamic configuration still gives back its rules: the first run starts from it,
    /// and nothing is stored before.
    pub(super) loaded: Option<Saved>,
    /// The time off is still to be noted, when the database can be read.
    pub(super) was_away: bool,
}

impl State {
    /// Takes the files into use, without the rules of these names.
    pub(super) fn start(&mut self, refused: BTreeSet<String>, saved: Saved, tell: impl Fn(&str)) {
        for (name, path) in self.files.alerts() {
            if refused.contains(name) && !self.refused.contains(name) {
                let path = path.display();
                tell(&format!("{path}: {}", refusal(name)));
            }
        }
        let files = self.files.rules(&refused, &self.changes.off);
        let overrides = self.changes.overrides.clone();
        self.engine = Engine::new(files, overrides, DEFAULT_INTERVAL_MS, saved);
        self.refused = refused;
        self.has_new_rules = true;
    }

    /// What the rules say now about the alerts that were there before.
    pub(super) fn find_origins(&mut self, default_recipient: &str) {
        for described in self.engine.described_alerts() {
            if let Some(shown) = self.shown.get_mut(&described.alert.id) {
                shown.origin = origin(
                    &self.files,
                    &mut self.store,
                    &self.engine,
                    &described,
                    &shown.place,
                    default_recipient,
                );
            }
        }
    }

    pub(super) fn save(&mut self, time_ms: i64, news: &mut News, is_last: bool) {
        let state = Stored {
            engine: &self.engine,
            shown: &self.shown,
            mails: self.mails.all(),
            changed: self.mails.changed(),
            files: &self.files,
        };
        if self
            .store
            .save(time_ms, &state, news, is_last, tell_problem)
        {
            self.mails.set_stored();
        }
    }

    /// The first transitions of the alerts with levels that are well.
    pub(super) fn beginnings(&self, time_ms: i64, messages: &[Message]) -> Vec<Message> {
        let changed: HashSet<u32> = messages.iter().map(|message| message.alert).collect();
        let is_new = |id: u32| {
            let shown = self.shown.get(&id);
            shown.is_some_and(|shown| shown.transition.is_none()) && !changed.contains(&id)
        };
        alerts(&self.engine)
            .filter(|(rule, alert)| rule.settings.has_levels() && is_new(alert.id))
            .map(|(_, alert)| alert.beginning(time_ms))
            .collect()
    }

    /// Gives each new alert its place.
    pub(super) fn find_places<D: Daemon>(
        &mut self,
        time_ms: i64,
        world: &World<'_, D>,
        default_recipient: &str,
    ) {
        let mut used: HashSet<(&str, String, String)> = HashSet::new();
        for (rule, alert) in alerts(&self.engine) {
            if let Some(Shown { place, .. }) = self.shown.get(&alert.id) {
                used.insert((&rule.name, place.node.clone(), place.chart.clone()));
            }
        }
        let mut numbers = place::Numbers::default();
        for described in self.engine.described_alerts() {
            let Described { rule, alert, .. } = described;
            if self.shown.contains_key(&alert.id) {
                continue;
            }
            // A panic costs this alert only, which is then not shown and not told.
            let found = catch_unwind(AssertUnwindSafe(|| {
                let series = world.selected(&rule.query, time_ms);
                let is_used = |node: &str, chart: &str| {
                    used.contains(&(&*rule.name, node.to_owned(), chart.to_owned()))
                };
                let place = place::place(
                    rule,
                    &alert.labels,
                    &series,
                    world.nodes,
                    is_used,
                    &mut numbers,
                );
                let origin = origin(
                    &self.files,
                    &mut self.store,
                    &self.engine,
                    &described,
                    &place,
                    default_recipient,
                );
                (place, origin)
            }));
            let Ok((place, origin)) = found else {
                tell_problem(&format!(
                    "the alert {}: a defect stopped it from being shown",
                    rule.name
                ));
                continue;
            };
            used.insert((&rule.name, place.node.clone(), place.chart.clone()));
            self.shown.insert(alert.id, Shown::new(place, origin));
        }
    }

    /// The raised alerts, the newest first.
    pub(super) fn raised(&self) -> Raised {
        let raised = alerts(&self.engine).filter_map(|(rule, alert)| {
            let shown = self.shown.get(&alert.id)?;
            let since_ms = shown.changed_ms.unwrap_or_default();
            (alert.told > Level::Clear).then_some((Reverse(since_ms), alert.id, rule, alert, shown))
        });
        let mut newest: Vec<_> = raised.collect();
        newest.sort_unstable_by_key(|one| (one.0, one.1));
        let mut raised = Raised::default();
        for (Reverse(since_ms), id, rule, alert, shown) in newest {
            raised.add(&shown.place.node, alert.told, id, &rule.name, since_ms);
        }
        raised
    }

    /// The readers of [`Engine::alerts`], in its order.
    fn readers(&self) -> impl Iterator<Item = slow::Reader> {
        let rules = self.engine.alerts();
        slow::readers(rules.map(|(rule, ..)| (rule.name.as_str(), rule.query.text.as_str())))
    }

    /// What is wrong with each rule, in the order of [`Engine::alerts`]. A run without a new answer says nothing about that.
    pub(super) fn errors_of_rules(&self) -> Vec<Option<String>> {
        let errors = self.engine.alerts().zip(self.readers());
        errors
            .map(|((.., error), reader)| match error {
                Some(slow::NOT_NEW) => self.errors.get(&reader).cloned(),
                error => error.map(str::to_owned),
            })
            .collect()
    }

    /// Keeps what the runs without a new answer need, and notes when the values of this run were asked.
    pub(super) fn note_slow<D: Daemon>(&mut self, time_ms: i64, world: &World<'_, D>) {
        let answered = world.answered.borrow();
        let readers: Vec<_> = self.readers().collect();
        for ((_, alerts, error), reader) in self.engine.alerts().zip(readers) {
            if let Some(&at_ms) = answered.get(&reader) {
                for alert in alerts.values() {
                    if alert.value_ms == Some(time_ms) {
                        self.asked.insert(alert.id, (time_ms, at_ms));
                    }
                }
            }
            match error {
                Some(slow::NOT_NEW) => {}
                Some(error) => _ = self.errors.insert(reader, error.to_owned()),
                None => _ = self.errors.remove(&reader),
            }
        }
    }

    /// Tells each problem of a rule once, as long as it lasts.
    pub(super) fn tell_problems(&mut self) {
        let problems = self.engine.alerts().zip(self.errors_of_rules());
        let problem = |((rule, ..), error): ((&Rule, _, _), Option<String>)| {
            Some(format!("the alert {}: {}", rule.name, error?))
        };
        let problems: BTreeSet<_> = problems.filter_map(problem).collect();
        for problem in problems.difference(&self.problems) {
            tell_problem(problem);
        }
        self.problems = problems;
    }
}

fn origin(
    files: &Files,
    store: &mut Store,
    engine: &Engine,
    described: &Described<'_>,
    place: &Place,
    default_recipient: &str,
) -> Origin {
    let Described {
        file, rule, alert, ..
    } = described;
    let settings = engine.settings(rule, alert);
    let definition = Definition::new(
        &place.context,
        rule,
        &settings,
        described.every_ms,
        default_recipient,
    );
    let path = files.path(file).unwrap_or(Path::new(file));
    Origin {
        name: (*file).into(),
        path: path.display().to_string(),
        line: rule.line,
        expr: rule.query.text.clone(),
        definition: store.define(&definition),
    }
}

pub(super) fn alerts(engine: &Engine) -> impl Iterator<Item = (&Rule, &Alert)> {
    engine
        .alerts()
        .flat_map(|(rule, alerts, _)| alerts.values().map(move |alert| (rule, alert)))
}
