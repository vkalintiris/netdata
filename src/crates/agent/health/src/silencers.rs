// SPDX-License-Identifier: GPL-3.0-or-later
//! What users silenced, for the alerts of all hosts, and the file that keeps it over a restart.

use std::ffi::OsStr;
use std::os::unix::ffi::OsStrExt as _;
use std::path::Path;
use std::sync::{Arc, Mutex};

use netdata_health_engine::files;
use netdata_health_engine::silencers::{Answer, Silence, Silencers, Subject};

use crate::Health;
use crate::health::lock;

/// A longer file is not read: it is none that Netdata wrote.
const LONGEST_FILE: usize = 64 << 20;

#[derive(Default)]
pub(crate) struct Silenced {
    /// The engine of a host uses them for a whole pass.
    silencers: Mutex<Arc<Silencers>>,
    /// Held from a change until it is saved, so that the file always has the last one.
    saving: Mutex<()>,
}

impl Silenced {
    pub(crate) fn in_use(&self) -> Arc<Silencers> {
        lock(&self.silencers).clone()
    }
}

impl Health {
    #[must_use]
    pub fn are_all_disabled(&self) -> bool {
        self.silencers.in_use().disable_all()
    }

    /// Whether nothing is to be sent for an alert of `alerts.d` on this node. To disable an alert of `health.d` stops it, but a rule
    /// cannot leave out one of its alerts: that is only silent.
    pub fn is_silenced(&self, node: &[u8], alert: &[u8], chart: &[u8], context: &[u8]) -> bool {
        let subject = Subject {
            alert,
            chart,
            context,
            host: node,
        };
        self.silencers.in_use().silence(subject) != Silence::None
    }

    /// Nothing is silenced until the file is loaded.
    pub(crate) fn load_silencers(&self) {
        let file = &self.settings.silencers_file;
        let name = String::from_utf8_lossy(file);
        if !files::exists(file) {
            tracing::info!(
                "Cannot open the file {name}, so Netdata will work with the default health configuration."
            );
            return;
        }
        // only a regular file: to open a pipe can block for ever
        let is_file = Path::new(OsStr::from_bytes(file)).is_file();
        let read = is_file.then(|| files::read_short(file, LONGEST_FILE));
        let Some(Ok(Some(text))) = read else {
            tracing::error!(
                "Cannot read health silencers file {name}: it is no regular file, or not readable, or larger than {LONGEST_FILE} bytes."
            );
            return;
        };
        let Some(silencers) = Silencers::from_json(&text) else {
            tracing::error!("Cannot parse health silencers file {name}");
            return;
        };
        *lock(&self.silencers.silencers) = Arc::new(silencers);
        tracing::info!("Parsed health silencers file {name}");
    }

    /// Does what a query of the management API asks for, and saves it. Who asks may do so: that is for the caller to check.
    pub fn manage(&self, query: &[u8]) -> Answer {
        let _saving = lock(&self.silencers.saving);
        let (answer, text) = {
            let mut silencers = lock(&self.silencers.silencers);
            let answer = Arc::make_mut(&mut silencers).run(query);
            (answer, silencers.to_json())
        };
        if answer.is_change {
            let file = &self.settings.silencers_file;
            let name = String::from_utf8_lossy(file);
            match files::write(file, &text) {
                Ok(()) => tracing::info!("Silencer changes written to {name}"),
                Err(error) => tracing::error!(
                    "Silencer changes could not be written to {name}. Error {}",
                    files::reason(&error)
                ),
            }
        }
        answer
    }
}
