// SPDX-License-Identifier: GPL-3.0-or-later

//! How the migration goes, in `/run/netdata-manager/migration.json`. A new start of the system forgets it.

use super::Before;
use crate::files::{self, Places};
use crate::status::Updater;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields, default)]
pub struct Progress {
    /// Who works on it.
    process: Option<Updater>,
    pub step: String,
    /// Why the last attempt failed.
    pub error: Option<String>,
    /// How to return to the earlier installation, once the new one has failed.
    pub back: Option<String>,
    /// The migration stopped the service, so it has to start it again.
    pub was_active: bool,
    /// It did. If the service does not run now, somebody else stopped it.
    pub was_started: bool,
    /// The state of a static installation is on its way, so nobody may start its Agent.
    pub is_moving: bool,
    /// The new service did not start, and the earlier one was started again.
    pub was_undone: bool,
    /// How often the earlier Agent was stopped in vain.
    pub stops: u32,
}

impl Progress {
    /// Goes on where another process stopped.
    pub fn load(places: &Places) -> Self {
        let mut progress: Progress = files::load(&places.migration()).unwrap_or_default();
        progress.process = Updater::of(std::process::id());
        progress
    }

    pub fn save(&self, places: &Places) -> Result<(), String> {
        files::save(&places.migration(), self)
    }

    /// Whether the service has to leave the Agent of a static installation alone now.
    pub fn is_moving(places: &Places) -> bool {
        let progress: Progress = files::load(&places.migration()).unwrap_or_default();
        progress.is_moving && progress.process.as_ref().is_some_and(Updater::runs)
    }

    /// For `status`. None if there is no migration.
    pub fn of_status(places: &Places) -> Option<Value> {
        let before = Before::exists(places).then(|| Before::read(places))??;
        let progress: Progress = files::load(&places.migration()).unwrap_or_default();
        let runs = progress.process.as_ref().is_some_and(Updater::runs);
        let step = match (&progress.step[..], runs) {
            ("", _) => "it has not begun".to_owned(),
            (step, true) => step.to_owned(),
            (step, false) => format!("no process works on it now, and the last one {step}"),
        };
        Some(json!({
            "step": step,
            "running": runs,
            "error": progress.error,
            "back": progress.back,
            "from": before.source(),
            "beside": before.other(),
        }))
    }
}
