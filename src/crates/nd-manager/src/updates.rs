// SPDX-License-Identifier: GPL-3.0-or-later

//! The service's side of unattended updates: it starts them when they are due, and learns how they ended.
//!
//! An update is a process of its own with the same code as the command, so nothing that a registry sends gets near the
//! service. It dies with the service, which it does no harm at any point.

use crate::checks::Checks;
use crate::configuration::{self, Configuration, LocalTime};
use crate::installation::Installation;
use crate::migrate::Before;
use crate::migrate::systemd::systemd_runs;
use crate::orphans::end_children_of;
use crate::package::Program;
use crate::run::duration;
use crate::schedule::{Clock, Need, Schedule, chance};
use crate::status::Updater;
use crate::sys::check;
use crate::{files, log, setup};
use std::io;
use std::os::unix::process::CommandExt;
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

/// The arguments of the command that the service runs.
pub const UNATTENDED: [&str; 2] = ["update", "--unattended"];

/// The same until the system has been taken over from earlier packages. It installs the first release.
const MIGRATION: [&str; 1] = ["migrate"];

/// How long an update may take to end after it was asked to.
const STOP: Duration = Duration::from_secs(5);

pub struct Updates {
    schedule: Schedule,
    saved: Instant,
    look_at: Instant,
    /// When to start in the window that is open now.
    start_at: Option<Instant>,
    job: Option<Job>,
    /// What was wrong with the configuration the last time.
    problem: Option<String>,
    /// Whether the Agent answers, while a migration is not complete.
    pub migration: Option<bool>,
    /// The migration was the last to run.
    had_turn: bool,
}

struct Job {
    process: Updater,
    /// The number of the last check before it.
    number: u64,
    is_migration: bool,
}

impl Updates {
    pub fn new(installation: &Installation) -> Self {
        let schedule = files::load(&installation.places.schedule()).unwrap_or_else(|e| {
            // The next update takes the place of a damaged one.
            log(&e);
            Schedule::default()
        });
        let now = Instant::now();
        Updates {
            schedule,
            saved: now,
            look_at: now,
            start_at: None,
            job: None,
            problem: None,
            migration: None,
            had_turn: false,
        }
    }

    /// The process that updates.
    pub fn process(&self) -> Option<&Updater> {
        self.job.as_ref().map(|job| &job.process)
    }

    /// Whether an update runs, or waits only for its time in the window that is open now.
    pub fn is_near(&self) -> bool {
        self.job.is_some() || self.start_at.is_some()
    }

    /// Does what is due. `need` is None if this is no time for an update. A new process is given to `spare`. Returns when
    /// to call this again, if no child ends before.
    pub fn tend(
        &mut self,
        installation: &Installation,
        need: Option<Need>,
        spare: impl FnOnce(libc::pid_t),
        now: Instant,
    ) -> Instant {
        let timing = &installation.package.timing;
        if let Some(job) = self.job.take_if(|job| !job.process.runs()) {
            self.ended(installation, &job);
        } else if self.job.is_some() {
            return now + timing.look;
        } else if now < self.look_at {
            return self.look_at;
        }
        self.look_at = now + timing.look;

        // It installs the first release. Then it has only to end, and must not keep an update away that repairs the Agent.
        let mut is_migration = match self.migration {
            Some(_) if need == Some(Need::First) => true,
            Some(answers) => answers && !self.had_turn,
            None => false,
        };
        // There it is a unit of its own, because the service cannot write to /etc.
        if is_migration && systemd_runs() {
            if need == Some(Need::First) {
                self.start_at = None;
                return self.look_at;
            }
            is_migration = false;
        }
        let need = need.or(is_migration.then_some(Need::Newer));
        let configuration = Configuration::load(&installation.places.configuration());
        let problem = configuration.as_ref().err().cloned();
        if self.problem != problem {
            if let Some(problem) = &problem {
                log(&format!("no updates until this is corrected: {problem}"));
            }
            self.problem = problem;
        }
        let configuration = match configuration {
            // It does not depend on what is allowed later.
            _ if is_migration => Some(Configuration::default()),
            other => other
                .ok()
                .filter(|c| c.updates != configuration::Updates::Off),
        };
        self.schedule.count(Clock::now(), configuration.is_some());
        if let Ok(changes) = installation.changes() {
            self.schedule.hold(changes.hold.as_ref());
        }
        let mut start_at = None;
        if let Some(configuration) = configuration
            && let Some(need) = need
        {
            // Whoever updated the package wants the release now.
            let is_behind = || {
                configuration.updates == configuration::Updates::Package
                    && installation.active().is_ok_and(|active| {
                        active.is_some_and(|a| a.build.version < installation.package.version)
                    })
            };
            // Nobody waits for days for a first release.
            let window = configuration.window.filter(|_| need != Need::First);
            let is_urgent = is_migration || is_behind();
            let need = if is_urgent { Need::First } else { need };
            self.schedule.needs(need, timing, chance());
            start_at = match self.schedule.left() {
                Duration::ZERO => match window {
                    None => Some(now),
                    // Other systems have the same window.
                    Some(window) => window.left(LocalTime::now()).map(|left| {
                        let most = timing.spread.min(left / 2);
                        let start_at = || now + most.mul_f64(chance());
                        self.start_at.unwrap_or_else(start_at)
                    }),
                },
                left => {
                    self.look_at = self.look_at.min(now + left);
                    None
                }
            };
        }
        self.start_at = start_at;
        if now.duration_since(self.saved) >= timing.save {
            self.save(installation);
        }
        if let Some(at) = start_at {
            if at <= now {
                self.start_at = None;
                self.start(installation, is_migration, spare);
            } else {
                self.look_at = self.look_at.min(at);
            }
        }
        self.look_at
    }

    fn start(
        &mut self,
        installation: &Installation,
        is_migration: bool,
        spare: impl FnOnce(libc::pid_t),
    ) {
        self.schedule
            .attempt(&installation.package.timing, chance());
        // Without a record, every start of the service would ask the registry. There is no room for a release either.
        if !self.save(installation) {
            return;
        }
        end_downloaders();
        let number = checks(installation).number;
        self.had_turn = is_migration;
        let command: &[&str] = if is_migration {
            &MIGRATION
        } else {
            &UNATTENDED
        };
        match spawn(&installation.package.manager, command) {
            Ok(pid) => {
                spare(pid as libc::pid_t);
                self.job = Updater::of(pid).map(|process| Job {
                    process,
                    number,
                    is_migration,
                });
            }
            Err(e) => log(&format!("cannot start an update: {e}")),
        }
    }

    fn ended(&mut self, installation: &Installation, job: &Job) {
        end_downloaders();
        let checks = checks(installation);
        let error = match checks.last {
            // It said why.
            _ if job.is_migration => {
                Before::exists(&installation.places).then(|| "it is not complete".into())
            }
            Some(last) if checks.number != job.number => last.error,
            // It said why, or somebody stopped it.
            _ => Some("it did not finish".into()),
        };
        self.schedule.count(Clock::now(), true);
        match error {
            None => {
                let package = installation.package.version;
                let active = installation.active().ok().flatten();
                if active.is_some_and(|active| active.build.version >= package) {
                    self.schedule.has_first();
                }
                self.schedule
                    .succeeded(&installation.package.timing, chance());
            }
            Some(_) => log(&format!(
                "the {} failed, and is tried again in {}",
                if job.is_migration {
                    "migration"
                } else {
                    "update"
                },
                duration(self.schedule.left())
            )),
        }
        self.save(installation);
    }

    fn save(&mut self, installation: &Installation) -> bool {
        self.saved = Instant::now();
        let saved = files::save(&installation.places.schedule(), &self.schedule);
        saved.map_err(|e| log(&e)).is_ok()
    }

    /// Ends an update that runs. Nothing of it is lost but the time.
    pub fn stop(&mut self, installation: &Installation) {
        if let Some(job) = self.job.take() {
            let pid = job.process.pid as libc::pid_t;
            let start = Instant::now();
            let mut signal = libc::SIGTERM;
            // Only this thread collects children, so the pid is still that of the update.
            while job.process.runs() && start.elapsed() < STOP * 2 {
                // SAFETY: kill() has no memory effects.
                unsafe { libc::kill(pid, signal) };
                if start.elapsed() >= STOP {
                    signal = libc::SIGKILL;
                }
                std::thread::sleep(Duration::from_millis(10));
            }
            end_downloaders();
        }
        self.schedule.count(Clock::now(), self.problem.is_none());
        self.save(installation);
    }
}

/// Ends what the downloader of an update left behind. The update does that too, but only this process is sure to find
/// everything once it has ended: somebody who took the downloader over can hide from it in namespaces of their own.
fn end_downloaders() {
    let Ok(user) = setup::downloader() else {
        return;
    };
    let left = end_children_of(user.uid, STOP);
    if !left.is_empty() {
        log(&format!("processes of the downloader do not end: {left:?}"));
    }
}

fn checks(installation: &Installation) -> Checks {
    files::load(&installation.places.checks()).unwrap_or_default()
}

/// Its output goes where that of the service goes.
fn spawn(program: &Program, arguments: &[&str]) -> io::Result<u32> {
    let parent = std::process::id() as libc::pid_t;
    let mut command = Command::new(&program.path);
    command
        .args(&program.args)
        .args(arguments)
        .stdin(Stdio::null());
    // SAFETY: these may be called between fork and exec, and the set is initialised before use.
    unsafe {
        command.pre_exec(move || {
            // The service reads its signals from a descriptor. The update has to die from them.
            let mut none = std::mem::zeroed();
            libc::sigemptyset(&mut none);
            check(libc::sigprocmask(
                libc::SIG_SETMASK,
                &none,
                std::ptr::null_mut(),
            ))?;
            check(libc::prctl(libc::PR_SET_PDEATHSIG, libc::SIGTERM, 0, 0, 0))?;
            // It may have died before.
            if libc::getppid() != parent {
                return Err(io::ErrorKind::NotFound.into());
            }
            Ok(())
        });
    }
    // Whoever collects the children of the service collects this one too.
    command.spawn().map(|child| child.id())
}
