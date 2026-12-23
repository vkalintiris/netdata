// SPDX-License-Identifier: GPL-3.0-or-later

//! The service's side of unattended updates: it starts them when they are due, and learns how they ended.
//!
//! An update is a process of its own with the same code as the command, so nothing that a registry sends gets near the
//! service. It dies with the service, which it does no harm at any point.

use crate::checks::Checks;
use crate::configuration::{Configuration, LocalTime};
use crate::installation::Installation;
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
}

struct Job {
    process: Updater,
    /// The number of the last check before it.
    number: u64,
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

        let configuration = Configuration::load(&installation.places.configuration());
        let problem = configuration.as_ref().err().cloned();
        if self.problem != problem {
            if let Some(problem) = &problem {
                log(&format!("no updates until this is corrected: {problem}"));
            }
            self.problem = problem;
        }
        let configuration = configuration.ok().filter(|c| c.updates);
        self.schedule.count(Clock::now(), configuration.is_some());
        if let Ok(changes) = installation.changes() {
            self.schedule.hold(changes.hold.as_ref());
        }
        let mut start_at = None;
        if let Some(configuration) = configuration
            && let Some(need) = need
        {
            self.schedule.needs(need, timing, chance());
            // Nobody waits for days for a first release.
            let window = configuration.window.filter(|_| need != Need::First);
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
                self.start(installation, spare);
            } else {
                self.look_at = self.look_at.min(at);
            }
        }
        self.look_at
    }

    fn start(&mut self, installation: &Installation, spare: impl FnOnce(libc::pid_t)) {
        self.schedule
            .attempt(&installation.package.timing, chance());
        // Without a record, every start of the service would ask the registry. There is no room for a release either.
        if !self.save(installation) {
            return;
        }
        end_downloaders();
        let number = checks(installation).number;
        match spawn(&installation.package.manager) {
            Ok(pid) => {
                spare(pid as libc::pid_t);
                self.job = Updater::of(pid).map(|process| Job { process, number });
            }
            Err(e) => log(&format!("cannot start an update: {e}")),
        }
    }

    fn ended(&mut self, installation: &Installation, job: &Job) {
        end_downloaders();
        let checks = checks(installation);
        let error = match checks.last {
            Some(last) if checks.number != job.number => last.error,
            // It said why, or somebody stopped it.
            _ => Some("it did not finish".into()),
        };
        self.schedule.count(Clock::now(), true);
        match error {
            None => self
                .schedule
                .succeeded(&installation.package.timing, chance()),
            Some(_) => log(&format!(
                "the update failed, and is tried again in {}",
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
fn spawn(program: &Program) -> io::Result<u32> {
    let parent = std::process::id() as libc::pid_t;
    let mut command = Command::new(&program.path);
    command
        .args(&program.args)
        .args(UNATTENDED)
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
