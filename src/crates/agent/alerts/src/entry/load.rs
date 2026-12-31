// SPDX-License-Identifier: GPL-3.0-or-later
// From netdata-alerts/src/entry.rs at 5e09cda807.
//! The rule files and the database, at the start and whenever the files changed.

use super::{Alerts, DEFECT, state::State, tell_problem};
use crate::{
    Daemon,
    cloud::Cloud,
    config::{Changes, DEFAULT_INTERVAL_MS},
    files::{Files, Found},
    mail::Mails,
    post::Raised,
    store::{Past, Store},
};
use nd_base::lock;
use netdata_alert_rules::engine::{Engine, Saved};
use netdata_health_engine::log::FIRST_OF_ALERTS_D;
use std::{
    cell::RefCell,
    collections::{BTreeMap, BTreeSet, HashMap},
    sync::{Arc, atomic::Ordering},
};
use uuid::Uuid;

/// How long the first run waits for a database that cannot be read, so that nobody is told again what is in it.
const DATABASE_WAIT_US: u64 = 60_000_000;

impl<D: Daemon> Alerts<D> {
    /// Reads the rule files, at the start and whenever they changed. The rules go on with their alerts, at the start with
    /// those in the database. Returns all that is wrong, a line for each problem, which the log has already.
    pub fn load(&self) -> Vec<String> {
        if self.is_stopping() {
            return Vec::new();
        }
        let problems = RefCell::default();
        let tell = |text: &str| {
            tell_problem(text);
            Vec::push(&mut problems.borrow_mut(), text.to_owned());
        };
        let _reading = lock(&self.reading);
        // not under the lock of the state: a slow disk would hold up all rules
        let found = self.find_files();
        let is_done = self.contain(|current| {
            let (mut state, saved) = match current.take() {
                Some(mut state) => {
                    let loaded = state.loaded.take();
                    let saved = loaded.unwrap_or_else(|| state.engine.save());
                    state.defective.clear();
                    state.panics.clear();
                    (state, saved)
                }
                None => {
                    let mut store = Store::new(self.database.clone());
                    let past = store.load(tell);
                    let unread_since = past.is_none().then(|| self.uptime());
                    if unread_since.is_some() {
                        tell("alerts.db cannot be read. No rule runs until it can, for a minute at most");
                    }
                    let (mut state, saved) = self.restore(store, past.unwrap_or_default());
                    state.unread_since = unread_since;
                    (state, saved)
                }
            };
            self.take_files(&mut state, found, saved, tell);
            *current = Some(state);
        });
        lock(&self.waits_since).get_or_insert_with(|| self.uptime());
        let mut problems = problems.into_inner();
        if is_done.is_none() {
            problems.push(DEFECT.into());
        }
        self.schedule.run_soon();
        problems
    }

    pub(super) fn find_files(&self) -> Found {
        let stock = self.options.stock_directory.as_deref();
        Found::read(&self.options.user_directory, stock, self.engine_options())
    }

    pub(super) fn take_files(
        &self,
        state: &mut State,
        found: Found,
        saved: Saved,
        tell: impl Fn(&str),
    ) {
        let options = self.engine_options();
        state.store.retention_ms =
            i64::try_from(self.options.log_retention.as_millis()).unwrap_or(i64::MAX);
        state.store.has_files = false;
        for problem in state.files.take(found) {
            tell(&problem);
        }
        self.list_all(&state.files, options);
        // Before the changes are taken: they have all rules of the dashboard only after this.
        let is_replayed = self.is_replayed.load(Ordering::Acquire);
        self.take_changes(state);
        let taken = self.taken(state);
        state.refused.clear();
        state.loaded = (!is_replayed).then(|| saved.clone());
        state.start(taken, saved, &tell);
        for problem in state.engine.override_problems() {
            tell(&problem);
        }
        self.publish(state);
    }

    /// A state with what an earlier daemon left, before the files are read.
    pub(super) fn restore(&self, store: Store, past: Past) -> (State, Saved) {
        let state = State {
            files: Files::restore(past.files, self.engine_options()),
            engine: Engine::new(
                Vec::new(),
                Vec::new(),
                DEFAULT_INTERVAL_MS,
                Saved::default(),
            ),
            store,
            mails: Mails::new(past.mails),
            refused: BTreeSet::new(),
            shown: past.shown,
            problems: BTreeSet::new(),
            has_new_rules: true,
            errors: HashMap::new(),
            asked: HashMap::new(),
            changes: Changes::default(),
            published: Arc::default(),
            cloud: Cloud::default(),
            raised: Raised::default(),
            unread_since: None,
            is_interrupted: false,
            defective: BTreeSet::new(),
            panics: BTreeMap::new(),
            loaded: None,
            was_away: false,
        };
        // any of the first half of its numbers
        let (random, _) = Uuid::new_v4().as_u64_pair();
        let new = Saved::starting_at(FIRST_OF_ALERTS_D | (random >> 34) as u32);
        (state, past.saved.unwrap_or(new))
    }

    /// Tries again to read the database that could not be read at the start. Whether the rules still wait for it.
    pub(super) fn awaits_database(&self, state: &mut State) -> bool {
        let Some(since) = state.unread_since else {
            return false;
        };
        match state.store.load(tell_problem) {
            Some(past) => {
                let store = std::mem::replace(&mut state.store, Store::new(self.database.clone()));
                let (mut read, saved) = self.restore(store, past);
                self.take_files(&mut read, self.find_files(), saved, tell_problem);
                if state.was_away {
                    read.engine.after_outage(self.now_ms());
                }
                *state = read;
                false
            }
            None if self.uptime().saturating_sub(since) < DATABASE_WAIT_US => true,
            None => {
                tell_problem(
                    "alerts.db still cannot be read. The rules run without it, and what it has is kept apart",
                );
                state.store.give_up();
                state.unread_since = None;
                false
            }
        }
    }
}
