// SPDX-License-Identifier: GPL-3.0-or-later

//! Takes over an earlier installation: the packages before version 3, or the static one in /opt/netdata.
//!
//! Each step looks at what is there and does only what is missing. So this can end at any point and start again, also after
//! a restart of the system. The earlier Agent runs until the first release is on the disk.

mod before;
mod copy;
mod dir;
pub mod netdata_conf;
pub mod progress;
mod settings;
pub mod systemd;
mod trees;

pub use before::Before;

use crate::commands::{BUSY, Commands, Failure, NO_ANSWER};
use crate::files::{self, Places};
use crate::launcher::Account;
use crate::run::duration;
use crate::say;
use crate::schedule::{Need, Schedule, chance};
use crate::service_lock::{holder, try_lock, wake};
use crate::status::{self, Outcomes, Status};
use netdata_conf::Origin;
use progress::Progress;
use std::fs::{self, File};
use std::io::ErrorKind;
use std::path::Path;
use std::time::{Duration, Instant};
use systemd::{Unit, systemd_runs};
use trees::Needs;

const STATIC: &str = "/opt/netdata";
const CONFIG: &str = "/etc/netdata";
const STATE: &str = "/var/lib/netdata";
/// By this, Netdata Cloud and parents know a system. In [`STATE`].
const IDENTITY: &str = "registry/netdata.public.unique.id";

/// Between two looks at what others do.
const LOOK: Duration = Duration::from_secs(1);

type Result<T> = std::result::Result<T, Failure>;

pub fn migrate(commands: &Commands) -> Result<()> {
    let places = &commands.installation.places;
    let lock = places.migration_lock();
    // Kept until the end.
    let _lock = match try_lock(&lock) {
        Ok(Ok(file)) => file,
        Ok(Err(pid)) => {
            return Err(Failure::new(
                BUSY,
                format!("process {pid} works on this already: see 'nd-manager status'"),
            ));
        }
        Err(e) => return Err(Failure::failed(format!("{}: {e}", lock.display()))),
    };
    let before = match Before::read(places) {
        Some(before) => before,
        // The scripts of the package were interrupted.
        None if systemd::has_guard() => Before::default(),
        None => {
            say!("There is no earlier installation to take over");
            return Ok(());
        }
    };
    let mut migration = Migration {
        commands,
        places,
        before,
        progress: Progress::load(places),
        has_systemd: systemd_runs(),
    };
    let result = migration.run();
    if let Err(e) = &result {
        migration.progress.error = Some(e.message.clone());
        migration.save();
    }
    result
}

struct Migration<'a> {
    commands: &'a Commands<'a>,
    places: &'a Places,
    before: Before,
    progress: Progress,
    has_systemd: bool,
}

impl Migration<'_> {
    fn run(&mut self) -> Result<()> {
        self.step("looks at the earlier installation");
        if self.before.strange > 0 {
            say!(
                "{} is damaged: {} lines were left out",
                self.places.before().display(),
                self.before.strange
            );
        }
        let unit = self.unit()?;
        let origin = self.before.origin();

        // All that can fail comes before the first change.
        let user = settings::user(origin, unit.as_ref())?;
        let account = settings::agent(self.places, user.as_ref())?;
        let needs = match self.before.has_state_to_copy() {
            true => Some(Needs::measure()?),
            false => None,
        };
        if let Some(needs) = &needs {
            needs.check()?;
        }

        self.step("takes over settings");
        settings::write_configuration(self.places, user.as_ref())?;
        if origin == Origin::Static {
            settings::take_over_job().map_err(Failure::failed)?;
        }
        if self.has_systemd {
            systemd::correct().map_err(Failure::failed)?;
        }
        // After a restart of the system, the service starts a release as soon as there is one.
        if !self.before.has_state_to_copy() {
            settings::correct_netdata_conf(origin).map_err(Failure::failed)?;
        }

        let spare = needs.map(|needs| needs.beside(self.places)).transpose()?;
        self.install(spare.unwrap_or(0))?;
        if !self.change_over(&account)? {
            return Ok(());
        }

        self.step("cleans up");
        clean_up(origin);
        if let Some(unit) = self.unit()?
            && let Some(file) = unit.other_file()
        {
            say!(
                "Look at {file}: it takes the place of the unit of the package, so what that has new does not apply"
            );
        }
        self.finish()
    }

    /// Fails only if the system is out of order.
    fn unit(&self) -> Result<Option<Unit>> {
        let unit = self.has_systemd.then(Unit::load).transpose();
        unit.map_err(Failure::failed)
    }

    fn step(&mut self, step: &str) {
        self.progress.step = step.to_owned();
        self.save();
    }

    /// Only for `status` and for a next attempt, which goes on without it.
    fn save(&self) {
        if let Err(e) = self.progress.save(self.places) {
            say!("{e}");
        }
    }

    /// Waits as long as it takes: until then the earlier Agent runs, if it still can.
    fn install(&mut self, spare: u64) -> Result<()> {
        let timing = &self.commands.installation.package.timing;
        let mut schedule = Schedule::default();
        schedule.needs(Need::First, timing, chance());
        while !self.has_release()? {
            self.step("installs the first release");
            schedule.attempt(timing, chance());
            let Err(failure) = self.commands.install_first(spare) else {
                continue;
            };
            if !failure.is_passing {
                return Err(failure);
            }
            let pause = schedule.left();
            say!(
                "{}. The next attempt is in {}",
                failure.message,
                duration(pause)
            );
            self.progress.error = Some(failure.message);
            self.step("waits for the next attempt to install the first release");
            // An administrator may install one meanwhile.
            let until = Instant::now() + pause;
            while Instant::now() < until && !self.has_release()? {
                std::thread::sleep(LOOK.min(until.saturating_duration_since(Instant::now())));
            }
        }
        self.progress.error = None;
        Ok(())
    }

    fn has_release(&self) -> Result<bool> {
        let active = self.commands.installation.active();
        active
            .map(|active| active.is_some())
            .map_err(Failure::failed)
    }

    /// Replaces the earlier Agent by the new one. Returns whether that is complete.
    fn change_over(&mut self, account: &Account) -> Result<bool> {
        let lock = self.places.lock();
        let runs = || {
            holder(&lock)
                .map(|pid| pid.is_some())
                .map_err(Failure::failed)
        };
        // Otherwise the service is nd-manager already, and waits for this.
        if self.has_systemd && !runs()? && !self.progress.was_started {
            // Again, because it may have grown while the release was downloaded.
            if self.before.has_state_to_copy() {
                Needs::measure()?.check()?;
            }
            self.step("stops the earlier Agent");
            if self.unit()?.is_some_and(|unit| unit.is_active()) {
                self.progress.was_active = true;
                self.save();
                say!("Stopping the earlier Agent");
            }
            systemd::stop().map_err(Failure::failed)?;
        }
        if self.has_systemd {
            systemd::remove_guard().map_err(Failure::failed)?;
        }
        if self.before.has_state_to_copy() {
            self.step("copies the state of the static installation");
            let patience = self.commands.installation.package.timing.stop;
            trees::end_agent(patience)?;
            trees::move_out(&mut self.before, self.places, account, || {
                settings::correct_netdata_conf(Origin::Static).map_err(Failure::failed)
            })?;
        }

        self.step("waits until the new Agent answers");
        let mut problem = None;
        if !wake(&lock).map_err(Failure::failed)? {
            let Some(unit) = self.unit()? else {
                say!("Start the service: it completes the migration when the Agent answers");
                return Ok(false);
            };
            let is_wanted = self.progress.was_active || unit.is_enabled();
            if unit.is_masked() || !is_wanted {
                say!(
                    "The service is off, as before: 'systemctl enable --now netdata' starts the new Agent"
                );
                return Ok(true);
            }
            if !self.progress.was_started {
                say!("Starting the new Agent");
                problem = systemd::start().err();
                self.progress.was_started = true;
                self.save();
            }
        }
        self.wait_for_answer(problem)
    }

    fn wait_for_answer(&mut self, problem: Option<String>) -> Result<bool> {
        let patience = self.commands.installation.package.timing.patience;
        let give_up_at = Instant::now() + patience;
        let failed = loop {
            if status::read(&self.places.status()).is_some_and(|status| status.answers) {
                say!("The new Agent answers");
                self.progress.back = None;
                return Ok(true);
            }
            // Also that of a service that has ended.
            let last = files::load::<Status>(&self.places.status()).unwrap_or_default();
            if let Some(Outcomes::Fails(reason)) = last.outcome.map(|outcome| outcome.result) {
                break format!("the new Agent fails: {reason}");
            }
            let runs = holder(&self.places.lock())
                .map_err(Failure::failed)?
                .is_some();
            if !runs && self.unit()?.is_none_or(|unit| !unit.is_active()) {
                let Some(problem) = problem else {
                    say!("The service was stopped. The migration goes on when it starts again");
                    return Ok(false);
                };
                break format!("the service does not start: {problem}");
            }
            if Instant::now() >= give_up_at {
                let why = last.problem.map(|problem| format!(": {problem}"));
                break format!(
                    "the new Agent does not answer after {}{}",
                    duration(patience),
                    why.unwrap_or_default()
                );
            }
            std::thread::sleep(LOOK);
        };
        self.progress.back = self.before.way_back();
        let back = self.progress.back.as_ref();
        let back = back.map(|back| format!(". To return to the earlier installation: {back}"));
        Err(Failure::new(
            NO_ANSWER,
            format!(
                "{failed}. See 'journalctl --namespace=netdata -u netdata'{}",
                back.unwrap_or_default()
            ),
        ))
    }

    /// From here on there is nothing to go on with.
    fn finish(&self) -> Result<()> {
        let path = self.places.before();
        let error = |e: std::io::Error| Failure::failed(format!("{}: {e}", path.display()));
        match fs::remove_file(&path) {
            Err(e) if e.kind() != ErrorKind::NotFound => return Err(error(e)),
            _ => {}
        }
        File::open(&self.places.state)
            .and_then(|dir| dir.sync_all())
            .map_err(error)?;
        let _ = fs::remove_file(self.places.migration());
        say!("The migration is complete");
        Ok(())
    }
}

/// Nothing depends on it, so nothing of it is an error.
fn clean_up(origin: Origin) {
    // Packages of long ago made these, for files that no package has now.
    for path in ["/usr/share/netdata/www", "/var/lib/netdata/www"] {
        let is_set = |path| systemd::output("dpkg-statoverride", &["--list", path]).is_ok();
        if Path::new(path).symlink_metadata().is_err()
            && is_set(path)
            && systemd::output("dpkg-statoverride", &["--remove", path]).is_ok()
        {
            say!("Removed the dpkg-statoverride of {path}, which does not exist any more");
        }
    }
    settings::report_paths();
    if origin == Origin::Static {
        say!("The static installation is not in use any more. To delete it: rm -rf {STATIC}");
    }
}
