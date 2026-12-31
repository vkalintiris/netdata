// SPDX-License-Identifier: GPL-3.0-or-later
// From netdata-alerts/src/entry.rs at 5e09cda807.
//! What the dynamic configuration of the dashboard asks of the rules, and what it is told of them.

use super::{Alerts, world::World};
use crate::{
    Daemon,
    config::{self, Answer, Command, Listed},
    files::Files,
    page::{self, ACCEPTED_BUT_OFF, BUSY, Form, OK, REFUSED, ROOT},
    published::refusal,
    trial::Trial,
};
use nd_base::lock;
use netdata_promql_engine::EngineOptions;
use std::{
    panic::{AssertUnwindSafe, catch_unwind},
    sync::TryLockError,
    time::{Duration, Instant},
};

/// How long the trial of a change may take, and twice that when its last query is slow.
const TRIAL_TIME: Duration = Duration::from_secs(5);

fn full_id(id: &str) -> String {
    format!("{ROOT}:{id}")
}

impl<D: Daemon> Alerts<D> {
    /// Tells the dynamic configuration of the alerts in the files. It calls back with what the user changed, now and in an
    /// earlier daemon, and [`configure`](Self::configure) takes that.
    pub(super) fn list_all(&self, files: &Files, options: EngineOptions) {
        let gone = lock(&self.config).set_files(files, options);
        let page = self.daemon.page();
        for name in gone {
            page.unlist(&full_id(&config::to_id(&name)));
        }
        page.list_place();
        let listed = lock(&self.config).listed();
        for one in &listed {
            self.list(one);
        }
    }

    fn list(&self, one: &Listed) {
        let id = full_id(&config::to_id(&one.name));
        // also one that is off: the dynamic configuration would take that for the user's wish at the next start
        self.daemon.page().list(&id, &one.source, one.origin, true);
    }

    /// What a user wants of the alerts on the dashboard. It never waits for a run.
    pub fn configure(&self, request: &page::Request<'_>) -> page::Answer {
        let Some(rest) = request.id.strip_prefix(ROOT) else {
            return page::message(REFUSED, "this is not the id of an alert");
        };
        let alert = rest.strip_prefix(':').unwrap_or_default();
        // the last part of the id in the dynamic configuration
        let id = if alert.is_empty() {
            request.added
        } else {
            alert
        };
        let is_stored = matches!(
            request.command,
            page::Command::Add
                | page::Command::Update
                | page::Command::Enable
                | page::Command::Disable
        );
        let page = self.daemon.page();
        // before it is used: else it is gone after a restart
        if is_stored && !request.is_saved && !page.can_store(&full_id(id)) {
            return page::message(REFUSED, "the name of the alert is too long");
        }
        let json = request.payload;
        let (command, form) = match request.command {
            page::Command::Add | page::Command::Update => {
                let is_new = !request.is_saved;
                (Command::Change { json, is_new }, Form::Message)
            }
            page::Command::Remove => (Command::Remove, Form::Message),
            page::Command::Enable => (Command::Enable, Form::Message),
            page::Command::Disable => (Command::Disable, Form::Message),
            page::Command::Schema => (Command::Schema, Form::Json),
            page::Command::Get => (Command::Get, Form::Json),
            page::Command::ToFile => (Command::ToFile(json), Form::Yaml),
            page::Command::Test => {
                let (status, text) = self.try_out(id, json);
                return page::message(status, text);
            }
            page::Command::Restart => {
                return page::message(REFUSED, "alerts do not have this command");
            }
        };
        let (mut status, mut text) = self.answer(id, &command);
        if !(200..300).contains(&status) {
            return page::message(status, text);
        }
        if form == Form::Message {
            self.schedule.run_soon();
        }
        match request.command {
            page::Command::Add => {
                page.list(&full_id(id), request.source, page::Origin::Page, true);
                // it was switched off meanwhile, when the user wants that for this one or for all
                (status, text) = self.answer(id, &Command::State);
            }
            page::Command::Enable | page::Command::Disable => {
                page.show(&full_id(id), status != ACCEPTED_BUT_OFF);
            }
            _ => {}
        }
        page::Answer { status, form, text }
    }

    fn answer(&self, id: &str, command: &Command<'_>) -> Answer {
        let name = config::from_id(id);
        if matches!(command, Command::Change { is_new: true, .. }) {
            if self.daemon.is_taken(&name) == Some(true) {
                return (REFUSED, refusal(&name));
            }
            if name != id && config::to_id(&name) != id {
                // It would be a second entry for one alert.
                return (REFUSED, format!("write the name as {name}"));
            }
        }
        let answer = catch_unwind(AssertUnwindSafe(|| {
            lock(&self.config).answer(&name, command)
        }));
        answer.unwrap_or_else(|_| (REFUSED, "a defect ended the command".into()))
    }

    /// Tells the dynamic configuration again of alerts that a person set back to their file. Whether that is done for all.
    pub(super) fn list_again(&self) -> bool {
        let unlisted = lock(&self.config).unlisted();
        let mut is_done = true;
        for one in &unlisted {
            let id = full_id(&config::to_id(&one.name));
            if self.daemon.page().is_listed(&id) {
                is_done = false;
                continue;
            }
            self.list(one);
            lock(&self.config).set_listed(&one.name);
        }
        is_done
    }

    /// What a change would have done, without the lock of the alerts: they go on meanwhile.
    fn try_out(&self, id: &str, json: &str) -> Answer {
        let answer = catch_unwind(AssertUnwindSafe(|| self.try_now(id, json)));
        answer.unwrap_or_else(|_| (REFUSED, "a defect ended the test".into()))
    }

    fn try_now(&self, id: &str, json: &str) -> Answer {
        let _one = match self.trying.try_lock() {
            Ok(one) => one,
            Err(TryLockError::Poisoned(one)) => one.into_inner(),
            Err(TryLockError::WouldBlock) => return (BUSY, "another test runs, try again".into()),
        };
        if self.is_stopping() {
            return (BUSY, String::new());
        }
        let trial: Result<Trial, String> = lock(&self.config).trial(&config::from_id(id), json);
        let trial = match trial {
            Ok(trial) => trial,
            Err(problem) => return (REFUSED, problem),
        };
        let time_ms = self.now_ms();
        let Some(nodes) = self.read_nodes(time_ms) else {
            return (BUSY, String::new());
        };
        let start = Instant::now();
        let spent = || match self.is_stopping() {
            true => 1.0,
            false => start.elapsed().as_secs_f64() / TRIAL_TIME.as_secs_f64(),
        };
        let reads = |guid: &[u8]| nodes.runs(guid);
        let mut world = World::new(self, &reads, &nodes);
        world.end = Some(start + 2 * TRIAL_TIME);
        (OK, trial.run(&world, time_ms, spent))
    }
}
