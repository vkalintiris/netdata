// SPDX-License-Identifier: GPL-3.0-or-later

//! The main thread: starts the first program, reaps every program and stops them.
//!
//! It touches no descriptor that comes from a program, and waits for nothing but signals and deadlines.

use crate::caps::{CapSet, has_ambient_set};
use crate::orphans::{adopt_orphans, children};
use crate::policy::{Available, Policy, Program, RunAs};
use crate::proto::Request;
use crate::registry::{Id, KILL_WAIT, Shared, WAKE_SIGNAL};
use crate::service::Service;
use crate::spawn::{Progress, progress};
use crate::start::start;
use crate::sys::{check, close_inherited_on_exec, retry};
use std::collections::{BTreeMap, BTreeSet};
use std::fs::File;
use std::io;
use std::os::fd::{AsFd, AsRawFd, FromRawFd, OwnedFd};
use std::path::PathBuf;
use std::sync::Arc;
use std::time::{Duration, Instant};

pub struct Account {
    pub uid: libc::uid_t,
    pub gid: libc::gid_t,
    pub groups: Vec<libc::gid_t>,
}

pub struct Config {
    pub policy: Policy,
    /// The directory the paths of the policy are relative to.
    pub release: PathBuf,
    pub netdata: Account,
    /// Set if everything runs as the user of this process, which is not root, because it lacks these capabilities. Only
    /// for a release without a store: the service of a system must not lose its privileges unnoticed.
    pub own_user: Option<CapSet>,
    /// The environment every program starts with.
    pub env: BTreeMap<String, String>,
    /// The environment of the service, for the programs whose policy entry asks for it.
    pub service_env: BTreeMap<String, String>,
    /// The working directory of every program.
    pub directory: PathBuf,
    /// How long a program gets to exit, unless its policy entry says otherwise.
    pub stop_grace: Duration,
}

pub struct Launcher {
    shared: Arc<Shared>,
    signals: Arc<Signals>,
}

/// A program the manager started on its own behalf.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Root(Id);

/// The signals this process handles.
pub struct Signals(OwnedFd);

/// What arrived since the last look.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Seen {
    /// One of them asks to stop.
    pub stop: bool,
    pub hangup: bool,
}

/// What happened since the last round of [`Launcher::watch`].
pub struct Round {
    pub hangup: bool,
    /// Programs that ended, with their wait status.
    pub exits: Vec<(Root, i32)>,
}

pub enum Order {
    /// Keeps the first program running, and asks again at this time or when something happens.
    Go(Option<Instant>),
    /// Stops it, and kills it if it takes longer than this. The watcher is not asked again.
    StopWithin(Duration),
}

/// Decides in each round of [`Launcher::watch`] whether the first program goes on.
pub trait Watcher {
    fn look(&mut self, launcher: &Launcher, round: &Round) -> Order;

    /// A signal asked the manager to stop, and the first program is about to be. Whoever sent it may not wait for the end.
    fn stopping(&mut self) {}
}

struct Unwatched;

impl Watcher for Unwatched {
    fn look(&mut self, _: &Launcher, _: &Round) -> Order {
        Order::Go(None)
    }
}

/// How the first program ended.
#[derive(Clone, Copy, Debug)]
pub struct Ended {
    pub wait_status: i32,
    /// A signal asked the manager to stop.
    pub stopped: bool,
}

/// What it takes to change user, limit capabilities and stop programs of another user.
const OWN_CAPABILITIES: [&str; 4] = ["kill", "setgid", "setuid", "setpcap"];

/// How many looks in a row have to find nothing until nothing is left.
const EMPTY_LOOKS: usize = 5;

/// How long the first program may take to start.
const START_TIMEOUT: Duration = Duration::from_secs(10);

/// What a service manager, a terminal or an administrator sends to stop the manager.
const STOP_SIGNALS: [libc::c_int; 3] = [libc::SIGTERM, libc::SIGINT, libc::SIGQUIT];

/// These mean something to the Agent, and may reach the manager with it or in its place. By default they would end the
/// manager and leave its programs behind. SIGHUP also tells a [`Watcher`] to look at the installation again.
const OTHER_SIGNALS: [libc::c_int; 3] = [libc::SIGHUP, libc::SIGUSR1, libc::SIGUSR2];

/// What this process lacks to run programs as other users.
pub fn missing_capabilities() -> Result<CapSet, String> {
    let available = CapSet::available().map_err(|e| e.to_string())?;
    Ok(CapSet::from_names(&OWN_CAPABILITIES)?.difference(available))
}

impl Launcher {
    /// Takes over the signals of this process. Call it, start() and run() on the same thread, before starting others:
    /// they inherit the blocked signals, and programs are stopped when the thread that started them ends.
    pub fn new(config: Config) -> Result<Self, String> {
        let signals = Signals::take().map_err(|e| e.to_string())?;
        Self::with_signals(config, Arc::new(signals), children())
    }

    /// Whether somebody asked it to stop before it has started anything.
    pub fn is_stopped(&self) -> bool {
        self.signals.look().is_ok_and(|seen| seen.stop)
    }

    /// For a manager that starts one release after another. The one before must have ended. `foreign` are the children
    /// that belong to neither: what the one before left behind does not.
    pub fn with_signals(
        config: Config,
        signals: Arc<Signals>,
        foreign: BTreeSet<libc::pid_t>,
    ) -> Result<Self, String> {
        let available = Available {
            capabilities: CapSet::available().map_err(|e| e.to_string())?,
            ambient: has_ambient_set(),
        };
        let missing = missing_capabilities()?;
        if let Some(lacks) = config.own_user {
            crate::log(&own_user_warning(&config, &available, lacks));
        } else if !missing.is_empty() {
            return Err(format!("the manager needs these capabilities: {missing}"));
        } else {
            if !available.ambient {
                crate::log(
                    "this kernel gives capabilities only to root (Linux 4.3 can do more): other programs run without them, or not at all",
                );
            }
            for (name, program) in installed(&config) {
                if let Some(limits) = limits(program, available.to(program.user)) {
                    crate::log(&format!("'{name}' {limits}"));
                }
            }
        }
        close_inherited_on_exec();
        adopt_orphans().map_err(|e| format!("cannot adopt orphans: {e}"))?;
        Ok(Self {
            signals,
            shared: Shared::new(config, available, foreign),
        })
    }

    /// Starts a program on the manager's own behalf. Returns once it runs.
    pub fn start(&mut self, request: &Request, stdio: [OwnedFd; 3]) -> Result<Root, String> {
        let name = &request.program;
        let (id, spawned) = start(&self.shared, request, &stdio, None)?;
        let deadline = Instant::now() + START_TIMEOUT;
        loop {
            match progress(spawned.report.as_fd()) {
                Progress::Running => return Ok(Root(id)),
                Progress::Failed(reason) => return Err(format!("cannot start '{name}': {reason}")),
                Progress::Starting if Instant::now() >= deadline => {
                    self.shared.registry().kill(id);
                    return Err(format!("cannot start '{name}': it takes too long"));
                }
                Progress::Starting => {}
            }
            wait(&spawned.report, Some(deadline)).map_err(|e| e.to_string())?;
        }
    }

    /// Asks `program` something on the manager's own behalf, and kills it if it has not ended within `limit`. The
    /// watcher learns how it ended. The request must leave out what the program needs from the manager.
    pub fn ask(&self, request: &Request, limit: Duration) -> Result<Root, String> {
        let nothing = || File::options().read(true).write(true).open("/dev/null");
        let stdio = [nothing(), nothing(), nothing()].map(|file| {
            file.map(OwnedFd::from)
                .map_err(|e| format!("/dev/null: {e}"))
        });
        let [stdin, stdout, stderr] = stdio;
        // If it cannot be executed, its exit code tells.
        let (id, _) = start(&self.shared, request, &[stdin?, stdout?, stderr?], None)?;
        self.shared.registry().limit(id, limit);
        Ok(Root(id))
    }

    /// Leaves a child of this process alone that somebody else has just started. Only its exit is collected.
    pub fn spare(&self, pid: libc::pid_t) {
        self.shared.registry().spare(pid);
    }

    /// Runs until `root` has exited, by itself or because a signal asked the manager to stop, then stops everything.
    /// Returns the wait status of `root`.
    pub fn run(&mut self, root: Root, service: &mut Service) -> io::Result<i32> {
        let ended = self.watch(root, service, &mut Unwatched)?;
        Ok(ended.wait_status)
    }

    /// Like [`Launcher::run`], with a `watcher` that may stop `root` too. Each round tells `service` that the manager
    /// works: it takes the lock the other threads use, so one that is stuck with it shows too.
    pub fn watch(
        &mut self,
        root: Root,
        service: &mut Service,
        watcher: &mut dyn Watcher,
    ) -> io::Result<Ended> {
        service.ready();
        let mut root_status = None;
        let mut stopping = false;
        let mut told = false;
        let mut give_up_at = None;
        loop {
            let seen = self.signals.look()?;
            stopping |= seen.stop;
            let mut round = Round {
                hangup: seen.hangup,
                exits: Vec::new(),
            };
            let closing = {
                let mut registry = self.shared.registry();
                for (id, status) in registry.reap()? {
                    if id == root.0 {
                        root_status = Some(status);
                    }
                    round.exits.push((Root(id), status));
                }
                registry.closing
            };
            // Without the lock, because it may start programs.
            let mut look_again = None;
            if root_status.is_none() && !stopping && !closing {
                match watcher.look(self, &round) {
                    Order::Go(at) => look_again = at,
                    Order::StopWithin(limit) => {
                        let mut registry = self.shared.registry();
                        registry.closing = true;
                        registry.stop(root.0);
                        registry.limit(root.0, limit);
                    }
                }
            }
            let deadline = {
                let mut registry = self.shared.registry();
                registry.expire(Instant::now());
                if let Some(status) = root_status {
                    registry.closing = true;
                    registry.stop_all();
                    if registry.running() == 0 {
                        let orphans = registry.kill_orphans();
                        let now = Instant::now();
                        let give_up_at = *give_up_at.get_or_insert(now + KILL_WAIT);
                        if orphans > 0 && now >= give_up_at {
                            crate::log(&format!("{orphans} orphans were killed but do not exit"));
                        }
                        if orphans == 0 || now >= give_up_at {
                            return Ok(Ended {
                                wait_status: status,
                                stopped: stopping,
                            });
                        }
                    }
                } else if stopping && !told {
                    told = true;
                    service.stopping();
                    watcher.stopping();
                    // The Agent stops its own plugins, so it goes first and the rest follow once it has gone.
                    registry.closing = true;
                    registry.stop(root.0);
                }
                registry.next_deadline().or(give_up_at)
            };
            let next_sign = service.alive(Instant::now());
            let next = deadline.into_iter().chain(next_sign).chain(look_again);
            self.signals.wait(next.min())?;
        }
    }

    /// Kills what the programs left running, as a service manager does before it starts a service again. Otherwise a
    /// plugin of the Agent that is gone could go on next to that of the new one. Returns how many are still there.
    pub fn end_leftovers(&self) -> io::Result<usize> {
        let give_up_at = Instant::now() + KILL_WAIT;
        let mut empty = 0;
        loop {
            let left = {
                let mut registry = self.shared.registry();
                registry.reap()?;
                registry.kill_leftovers(self.shared.config.netdata.uid)
            };
            // One that forks and exits all the time is not in every list, and each of its processes lives only shortly.
            empty = if left == 0 { empty + 1 } else { 0 };
            if empty == EMPTY_LOOKS || Instant::now() >= give_up_at {
                return Ok(left);
            }
            std::thread::sleep(Duration::from_millis(if left == 0 { 5 } else { 1 }));
        }
    }
}

impl Signals {
    /// Blocks the signals the manager handles. Whoever may send one before the manager looks for it finds it blocked.
    pub fn take() -> io::Result<Self> {
        receive_signals().map(Self)
    }

    /// Waits until one arrives or the deadline has passed.
    pub fn wait(&self, deadline: Option<Instant>) -> io::Result<()> {
        wait(&self.0, deadline)
    }

    /// Takes what arrived.
    pub fn look(&self) -> io::Result<Seen> {
        let mut seen = Seen::default();
        loop {
            // SAFETY: the buffer is a valid signalfd_siginfo and its size is given.
            let (n, signal) = unsafe {
                let mut info: libc::signalfd_siginfo = std::mem::zeroed();
                let size = size_of_val(&info);
                (
                    libc::read(self.0.as_raw_fd(), (&raw mut info).cast(), size),
                    info.ssi_signo,
                )
            };
            if n > 0 {
                seen.stop |= STOP_SIGNALS.contains(&(signal as i32));
                seen.hangup |= signal as i32 == libc::SIGHUP;
                continue;
            }
            let error = io::Error::last_os_error();
            match error.kind() {
                io::ErrorKind::WouldBlock => return Ok(seen),
                io::ErrorKind::Interrupted => {}
                _ => return Err(error),
            }
        }
    }
}

/// The policy also names programs of components that this system does not have.
fn installed(config: &Config) -> impl Iterator<Item = (&String, &Program)> {
    let programs = config.policy.programs.iter();
    programs.filter(|(_, program)| config.release.join(&program.path).exists())
}

/// What the administrator should know if everything runs as the user of the manager.
fn own_user_warning(config: &Config, available: &Available, lacks: CapSet) -> String {
    let refused: Vec<&str> = installed(config)
        .filter(|(_, program)| {
            program.user == RunAs::Setuid || program.granted(available.to(program.user)).is_err()
        })
        .map(|(name, _)| name.as_str())
        .collect();
    let mut text = format!(
        "WARNING: it lacks these capabilities: {lacks}. So the Agent and all plugins run as the user with the number {}, without privileges, and see less of the system and of the processes of others",
        config.netdata.uid
    );
    if !refused.is_empty() {
        text += &format!(". These cannot start: {}", refused.join(", "));
    }
    text
}

/// What the administrator should know about a program that cannot get all it is meant to.
fn limits(program: &Program, available: CapSet) -> Option<String> {
    let granted = match program.granted(available) {
        Ok(granted) => granted,
        Err(missing) => {
            return Some(format!(
                "cannot start without these capabilities: {missing}"
            ));
        }
    };
    let best = program.first_of.first().copied().unwrap_or_default();
    let missing = program
        .optional_capabilities
        .union(best)
        .difference(granted);
    let instead = granted.difference(
        program
            .capabilities
            .union(program.optional_capabilities)
            .union(best),
    );
    if missing.is_empty() {
        return None;
    }
    let mut text = format!("runs without these capabilities: {missing}");
    if !instead.is_empty() {
        text += &format!("; it gets these instead: {instead}");
    }
    Some(text)
}

/// Blocks the signals the manager handles and returns a descriptor to read them from.
fn receive_signals() -> io::Result<OwnedFd> {
    extern "C" fn ignore(_: libc::c_int) {}
    // SAFETY: the signal sets are initialised before use, the handler does nothing, and the new descriptor is owned by
    // nobody else.
    unsafe {
        let mut set = std::mem::zeroed();
        libc::sigemptyset(&mut set);
        for signal in STOP_SIGNALS
            .into_iter()
            .chain(OTHER_SIGNALS)
            .chain([libc::SIGCHLD])
        {
            libc::sigaddset(&mut set, signal);
        }
        let mut blocked = set;
        libc::sigaddset(&mut blocked, WAKE_SIGNAL);
        check(libc::sigprocmask(
            libc::SIG_BLOCK,
            &blocked,
            std::ptr::null_mut(),
        ))?;
        // Only a signal with a handler interrupts a wait.
        let mut action: libc::sigaction = std::mem::zeroed();
        action.sa_sigaction = ignore as extern "C" fn(libc::c_int) as usize;
        check(libc::sigaction(WAKE_SIGNAL, &action, std::ptr::null_mut()))?;
        // With SIGCHLD ignored, which exec preserves, children would vanish without a status.
        libc::signal(libc::SIGCHLD, libc::SIG_DFL);
        Ok(OwnedFd::from_raw_fd(check(libc::signalfd(
            -1,
            &set,
            libc::SFD_CLOEXEC | libc::SFD_NONBLOCK,
        ))?))
    }
}

/// Waits until `fd` is readable or the deadline has passed.
fn wait(fd: &OwnedFd, deadline: Option<Instant>) -> io::Result<()> {
    let mut poll = libc::pollfd {
        fd: fd.as_raw_fd(),
        events: libc::POLLIN,
        revents: 0,
    };
    retry(|| {
        let timeout = deadline.map_or(-1, |at| {
            let left = at.saturating_duration_since(Instant::now());
            i32::try_from(left.as_millis() + 1).unwrap_or(i32::MAX)
        });
        // SAFETY: poll is one valid entry.
        unsafe { check(libc::poll(&mut poll, 1, timeout)) }
    })?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn missing_capabilities_are_explained() {
        let set = |names: &[&str]| CapSet::from_names(names).unwrap();
        let policy = Policy::from_json(
            r#"{"programs":{"p":{"path":"p","user":"netdata","optional_capabilities":["net_raw"],
            "first_of":[["perfmon"],["sys_admin"]]}}}"#,
        );
        let program = &policy.unwrap().programs["p"];
        for (available, expected) in [
            (&["net_raw", "perfmon", "sys_admin"][..], None),
            (
                &["sys_admin"],
                Some(
                    "runs without these capabilities: net_raw, perfmon; it gets these instead: sys_admin",
                ),
            ),
            (
                &["net_raw"],
                Some("cannot start without these capabilities: perfmon, or sys_admin"),
            ),
        ] {
            assert_eq!(limits(program, set(available)).as_deref(), expected);
        }
    }
}
