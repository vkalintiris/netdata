// SPDX-License-Identifier: GPL-3.0-or-later

//! Takes over an earlier installation: the packages before version 3, or the static one in /opt/netdata.
//!
//! Each step looks at what is there and does only what is missing. So this can end at any point and start again, also after
//! a restart of the system. The earlier Agent runs until the first release is on the disk.
//!
//! The programs of packages are gone, so there an error can never be the end: it is tried again. A static installation is
//! complete. Its Agent goes on after each error, also over restarts of the system, until the new service has started.

mod ahead;
mod before;
mod copy;
mod dir;
mod earlier;
mod leftovers;
pub mod netdata_conf;
pub mod progress;
mod settings;
pub mod systemd;
mod trees;
pub mod unused;

pub use before::Before;
pub use earlier::Earlier;

use crate::commands::{BUSY, Commands, Failure, NO_ANSWER, REFUSED};
use crate::files::{self, Places};
use crate::launcher::Account;
use crate::run::duration;
use crate::say;
use crate::schedule::{Need, Schedule, chance};
use crate::service_lock::{holder, try_lock, wake};
use crate::state;
use crate::status::{self, Outcomes, Status};
use ahead::Known;
use before::State;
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
/// How many times the first pause may last while no Agent runs.
const PAUSES_WITHOUT_AGENT: f64 = 8.0;

type Result<T> = std::result::Result<T, Failure>;

/// One attempt, for an administrator or for the service, which has a schedule.
pub fn migrate(commands: &Commands) -> Result<()> {
    attempt(commands, false)
}

/// Tries until nothing is left to do, or until only an administrator can help and an Agent runs that a restart of the
/// system starts again.
pub fn migrate_unattended(commands: &Commands) -> Result<()> {
    let places = &commands.installation.places;
    let timing = &commands.installation.package.timing;
    let mut schedule = Schedule::default();
    schedule.needs(Need::First, timing, chance());
    loop {
        schedule.attempt(timing, chance());
        let stops = Progress::load(places).stops;
        let Err(failure) = attempt(commands, true) else {
            return Ok(());
        };
        if is_final(places, &failure) {
            return Err(failure);
        }
        // Each time costs metrics, and for a large state not a few.
        let shortest = match Progress::load(places).stops {
            now if now == stops => Duration::ZERO,
            1 => timing.longest_first_retry,
            _ => timing.held,
        };
        let pause = schedule.left().max(shortest);
        let start = Instant::now();
        // Nobody holds the lock now, so an administrator can try it too.
        let longest = |has_agent: bool| match has_agent {
            true => pause,
            false => pause.min(
                timing
                    .first_retry
                    .mul_f64(PAUSES_WITHOUT_AGENT * (0.5 + chance())),
            ),
        };
        let mut until = longest(has_agent());
        say!(
            "{}. The next attempt is in {}",
            failure.message,
            duration(until)
        );
        let mut look_at = timing.look;
        // An administrator may install a release meanwhile.
        let has_release = || {
            let active = commands.installation.active();
            active.is_ok_and(|active| active.is_some())
        };
        let had_release = has_release();
        while start.elapsed() < until && is_pending(places) && has_release() == had_release {
            std::thread::sleep(LOOK.min(until.saturating_sub(start.elapsed())));
            // It may have ended meanwhile.
            if start.elapsed() >= look_at {
                look_at += timing.look;
                until = until.min(longest(has_agent()));
            }
        }
    }
}

fn is_pending(places: &Places) -> bool {
    Before::exists(places) || systemd::has_guard()
}

/// Whether the service runs an Agent, or tries to.
fn has_agent() -> bool {
    systemd_runs() && Unit::load().is_ok_and(|unit| unit.is_active())
}

/// Only if the earlier Agent goes on, and after a restart of the system as it did before.
fn is_final(places: &Places, failure: &Failure) -> bool {
    let has_static_unit = || {
        Before::read(places).is_some_and(|before| before.has_state_to_copy())
            && systemd_runs()
            && Unit::load().is_ok_and(|unit| unit.is_static())
    };
    failure.code == REFUSED && !failure.is_passing && has_static_unit()
}

fn attempt(commands: &Commands, is_unattended: bool) -> Result<()> {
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
        is_unattended,
        had_static: false,
    };
    let result = migration.run();
    if let Err(e) = &result {
        migration.progress.error = Some(e.message.clone());
        migration.progress.is_moving = false;
        if is_unattended {
            let step = match is_final(places, e) {
                true => "has given up, because only an administrator can help",
                false => "waits for the next attempt",
            };
            migration.progress.step = step.into();
        }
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
    is_unattended: bool,
    /// An Agent of the static installation ran, whoever started it.
    had_static: bool,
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
        say!("Taking over {}", self.before.source());
        if let Some(other) = self.before.other() {
            say!("Nothing is taken over from {other}, because its Agent was not in use");
        }
        let unit = self.unit()?;
        // It ended after the copy, and the earlier Agent has started again since. That one has what is newer.
        if self.before.state == State::Copied && unit.as_ref().is_some_and(Unit::is_static) {
            self.before.state = State::Copying;
            self.before.save(self.places).map_err(Failure::failed)?;
        }
        let origin = self.before.origin();
        let has_state = self.before.has_state_to_copy();

        // All that can fail comes before the first change.
        files::check_executable(&self.places.state).map_err(Failure::refused)?;
        let user = settings::user(origin, unit.as_ref())?;
        let account = settings::agent(self.places, user.as_ref())?;
        let spare = if has_state {
            trees::check(&account)?;
            if self.before.state == State::Copying {
                trees::make_room(&mut self.before, self.places)?;
            }
            let needs = Needs::measure(&Known::default())?;
            needs.check()?;
            needs.beside(self.places)?
        } else {
            0
        };
        settings::settle(origin, !has_state, unit.as_ref(), &account)?;

        self.step("takes over settings");
        settings::write_configuration(self.places, user.as_ref())?;
        if origin == Origin::Static || self.before.has_unused {
            settings::take_over_job().map_err(Failure::failed)?;
        }
        if origin == Origin::Package {
            // After a restart of the system, the service starts a release as soon as there is one. The earlier Agent of a
            // static installation could not work with this.
            if self.has_systemd {
                systemd::correct().map_err(Failure::failed)?;
            }
            settings::correct_netdata_conf(origin).map_err(Failure::failed)?;
        }

        self.install(spare)?;
        if has_state {
            if self.progress.was_undone {
                self.look_for_a_better_release();
            }
            self.replace_static(&account)?;
        } else {
            if self.before.state == State::Copied {
                // Before the last end, it ran.
                self.had_static = unused::read(self.places).is_some();
                self.change_unit()?;
            }
            self.stop_earlier()?;
        }
        // Setuid plugins of before left files of root, also deeper than where each start looks for them.
        state::take_over_files(&account, None);
        if !self.start_new()? {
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

    /// Waits as long as it takes, if nobody else does: until then the earlier Agent runs, if it still can.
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
            if !failure.is_passing || self.is_unattended {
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

    /// The one that is installed did not start here.
    fn look_for_a_better_release(&mut self) {
        self.step("looks for a newer release, because the service did not start with this one");
        if let Err(failure) = self.commands.update_unattended() {
            say!("{}", failure.message);
        }
    }

    /// Whether the service is nd-manager already.
    fn is_service_new(&self) -> Result<bool> {
        holder(&self.places.lock())
            .map(|pid| pid.is_some())
            .map_err(Failure::failed)
    }

    fn stop_earlier(&mut self) -> Result<()> {
        if !self.has_systemd {
            return Ok(());
        }
        // Otherwise it waits for this.
        if !self.is_service_new()? && !self.progress.was_started {
            self.step("stops the earlier Agent");
            if self.unit()?.is_some_and(|unit| unit.is_active()) {
                self.progress.was_active = true;
                self.save();
                say!("Stopping the earlier Agent");
            }
            systemd::stop().map_err(Failure::failed)?;
        }
        systemd::remove_guard().map_err(Failure::failed)
    }

    /// Stops the static Agent, and takes over its state. After an error, that Agent runs again.
    fn replace_static(&mut self, account: &Account) -> Result<()> {
        let timing = &self.commands.installation.package.timing;
        let mut known = Known::default();
        self.step("copies what it can while the earlier Agent runs");
        trees::make_room(&mut self.before, self.places)?;
        self.had_static = !trees::static_agents().is_empty();
        if self.had_static {
            trees::copy_ahead(&mut known, timing.rest)?;
        }
        // Again, because it may have grown while the release was downloaded.
        Needs::measure(&known)?.check()?;
        self.progress.was_started = false;
        self.progress.is_moving = true;
        let moved = self
            .stop_earlier()
            .and_then(|()| self.move_state(account, &mut known, timing.stop));
        moved.inspect_err(|_| self.return_to_static())
    }

    fn move_state(
        &mut self,
        account: &Account,
        known: &mut Known,
        patience: Duration,
    ) -> Result<()> {
        self.step("copies the rest of the state of the static installation");
        trees::end_agent(patience)?;
        trees::copy_rest(account, known)?;
        settings::correct_netdata_conf(Origin::Static).map_err(Failure::failed)?;
        let unit = systemd::read_kept().map_err(Failure::failed)?;
        // An earlier attempt may not have been able to put it back.
        let unit = unit.or_else(|| unused::read(self.places));
        unused::note(self.places, unit.as_deref()).map_err(Failure::failed)?;
        self.before.state = State::Copied;
        self.before.save(self.places).map_err(Failure::failed)?;
        self.change_unit()?;
        if let Some(pid) = trees::static_agents().first() {
            return Err(Failure::failed(format!(
                "somebody started the Agent of the static installation again while its state was copied, as process {pid}"
            )));
        }
        self.progress.is_moving = false;
        self.save();
        Ok(())
    }

    /// From here on, the service is that of the package.
    fn change_unit(&mut self) -> Result<()> {
        before::mark_moved(true).map_err(Failure::failed)?;
        systemd::remove_kept_unit().map_err(Failure::failed)?;
        if self.has_systemd {
            systemd::reload().map_err(Failure::failed)?;
            systemd::correct().map_err(Failure::failed)?;
        }
        Ok(())
    }

    /// What was copied is of no use then, because this Agent goes on with its own state.
    fn return_to_static(&mut self) {
        let mut problems = Vec::new();
        // First, because the system can end at any moment. A copied state with this unit means that its Agent goes on.
        let unit = unused::read(self.places).filter(|unit| !unit.is_empty());
        let result = unit.map_or(Ok(()), |unit| systemd::put_unit_back(&unit));
        let is_back = result.is_ok();
        problems.extend(result.err());
        self.before.state = State::Copying;
        let saved = self.before.save(self.places);
        if is_back && saved.is_ok() {
            problems.extend(unused::forget(self.places).err());
        }
        problems.extend(saved.err());
        problems.extend(before::mark_moved(false).err());
        problems.extend(systemd::undo_corrections().err());
        self.progress.is_moving = false;
        self.progress.was_started = false;
        self.progress.stops += 1;
        self.save();
        if self.has_systemd {
            problems.extend(systemd::reload().err());
        }
        // This service starts it itself.
        let is_woken = wake(&self.places.lock()).unwrap_or(false);
        if !is_woken && self.has_systemd && (self.progress.was_active || self.had_static) {
            match systemd::start() {
                Ok(()) => {
                    say!("The earlier Agent runs again");
                    // Who stops it from now on wants it to be off.
                    self.progress.was_active = false;
                    self.save();
                }
                Err(e) => problems.push(e),
            }
        }
        for problem in problems {
            say!("The return to the earlier Agent is not complete: {problem}");
        }
    }

    /// Returns whether the migration is complete.
    fn start_new(&mut self) -> Result<bool> {
        self.step("waits until the new Agent answers");
        let mut problem = None;
        if !wake(&self.places.lock()).map_err(Failure::failed)? {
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
            if !self.progress.was_started || unit.has_failed() {
                say!("Starting the new Agent");
                match systemd::start() {
                    Ok(()) => {
                        self.progress.was_started = true;
                        self.save();
                    }
                    Err(e) if unused::read(self.places).is_some() && !self.has_started()? => {
                        // Otherwise systemd would start it again beside the earlier one.
                        if let Err(e) = systemd::stop() {
                            say!("{e}");
                        }
                        self.progress.was_undone = true;
                        self.return_to_static();
                        return Err(Failure::failed(format!(
                            "the new service does not start: {e}"
                        )));
                    }
                    Err(e) => problem = Some(e),
                }
            }
        }
        self.wait_for_answer(problem)
    }

    /// Whether the service runs, or systemd will start it.
    fn has_service(&self) -> Result<bool> {
        Ok(self.is_service_new()? || self.unit()?.is_some_and(|unit| unit.is_active()))
    }

    /// Whether it runs now, or is about to. The unit says that a program that fails is started again, and that can be for ever.
    fn has_started(&self) -> Result<bool> {
        let runs = |unit: Unit| unit.is_active() && !unit.waits_for_restart();
        Ok(self.is_service_new()? || self.unit()?.is_some_and(runs))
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
            if !self.has_service()? {
                let has_failed = self.unit()?.is_some_and(|unit| unit.has_failed());
                let ended = || "it has failed: see 'systemctl status netdata'".to_owned();
                let Some(problem) = problem.or_else(|| has_failed.then(ended)) else {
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
        let log = if self.has_systemd {
            "'journalctl --namespace=netdata -u netdata'"
        } else {
            "/var/log/netdata/daemon.log"
        };
        Err(Failure::new(
            NO_ANSWER,
            format!("{failed}. See {log}{}", back.unwrap_or_default()),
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
        let _ = unused::forget(self.places);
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
    let has_paths = settings::report_paths();
    leftovers::report_plugins(origin == Origin::Static);
    if origin == Origin::Static {
        leftovers::remove_privileges();
        let used = trees::still_there();
        for path in &used {
            say!("{path} is a link into {STATIC}, so the Agent goes on with what is there");
        }
        // A runtime is built for the path where it was unpacked, so its copy still names files in the old place.
        let runtimes = fs::read_dir(format!("{STATE}/dem/runtime/generations"));
        if runtimes.is_ok_and(|mut found| found.next().is_some()) {
            say!(
                "The browser runtime of DEM still uses files in {STATIC}. Before you delete it, run: \
                 /var/lib/netdata-manager/store/current/usr/libexec/netdata/netdata-dem-runtime.sh install --agent \
                 /usr/sbin/netdata --allow-download"
            );
        }
        if has_paths {
            say!(
                "The programs in {STATIC} are not in use any more. Before you delete it, look at the files above: what they name there would be gone"
            );
        } else if !used.is_empty() {
            say!(
                "The programs in {STATIC} are not in use any more. Before you delete it, move these directories out of it"
            );
        } else {
            say!("The static installation is not in use any more. To delete it: rm -rf {STATIC}");
        }
    }
}
