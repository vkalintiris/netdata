// SPDX-License-Identifier: GPL-3.0-or-later

//! The main thread: starts the first program, reaps every program and stops them.
//!
//! It touches no descriptor that comes from a program, and waits for nothing but signals and deadlines.

use crate::caps::{CapSet, has_ambient_set};
use crate::orphans::adopt_orphans;
use crate::policy::{Available, Policy, Program};
use crate::proto::Request;
use crate::registry::{Id, KILL_WAIT, Shared, WAKE_SIGNAL};
use crate::service::Service;
use crate::spawn::{Progress, progress};
use crate::start::start;
use crate::sys::{check, close_inherited_on_exec, retry};
use std::collections::BTreeMap;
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
    signals: OwnedFd,
}

/// A program the manager started on its own behalf.
#[derive(Clone, Copy, Debug)]
pub struct Root(Id);

/// What it takes to change user, limit capabilities and stop programs of another user.
const OWN_CAPABILITIES: [&str; 4] = ["kill", "setgid", "setuid", "setpcap"];

/// How long the first program may take to start.
const START_TIMEOUT: Duration = Duration::from_secs(10);

/// What a service manager, a terminal or an administrator sends to stop the manager.
const STOP_SIGNALS: [libc::c_int; 3] = [libc::SIGTERM, libc::SIGINT, libc::SIGQUIT];

/// These mean something to the Agent, and may reach the manager with it or in its place. By default they would end the
/// manager and leave its programs behind.
const IGNORED_SIGNALS: [libc::c_int; 3] = [libc::SIGHUP, libc::SIGUSR1, libc::SIGUSR2];

impl Launcher {
    /// Takes over the signals of this process. Call it, start() and run() on the same thread, before starting others:
    /// they inherit the blocked signals, and programs are stopped when the thread that started them ends.
    pub fn new(config: Config) -> Result<Self, String> {
        let available = Available {
            capabilities: CapSet::available().map_err(|e| e.to_string())?,
            ambient: has_ambient_set(),
        };
        let missing = CapSet::from_names(&OWN_CAPABILITIES)?.difference(available.capabilities);
        if !missing.is_empty() {
            return Err(format!("the manager needs these capabilities: {missing}"));
        }
        if !available.ambient {
            crate::log(
                "this kernel gives capabilities only to root (Linux 4.3 can do more): other programs run without them, or not at all",
            );
        }
        for (name, program) in &config.policy.programs {
            if let Some(limits) = limits(program, available.to(program.user)) {
                crate::log(&format!("'{name}' {limits}"));
            }
        }
        close_inherited_on_exec();
        adopt_orphans().map_err(|e| format!("cannot adopt orphans: {e}"))?;
        Ok(Self {
            signals: receive_signals().map_err(|e| e.to_string())?,
            shared: Shared::new(config, available),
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

    /// Runs until `root` has exited, by itself or because a signal asked the manager to stop, then stops everything.
    /// Returns the wait status of `root`. Each round tells `service` that the manager works: it takes the lock the other
    /// threads use, so one that is stuck with it shows too.
    pub fn run(&mut self, root: Root, service: &mut Service) -> io::Result<i32> {
        service.ready();
        let mut root_status = None;
        let mut stopping = false;
        let mut give_up_at = None;
        loop {
            stopping |= self.drain_signals()?;
            let deadline = {
                let mut registry = self.shared.registry();
                for (id, status) in registry.reap()? {
                    if id == root.0 {
                        root_status = Some(status);
                    }
                }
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
                            return Ok(status);
                        }
                    }
                } else if stopping && !registry.closing {
                    service.stopping();
                    // The Agent stops its own plugins, so it goes first and the rest follow once it has gone.
                    registry.closing = true;
                    registry.stop(root.0);
                }
                registry.next_deadline().or(give_up_at)
            };
            let next_sign = service.alive(Instant::now());
            wait(&self.signals, deadline.into_iter().chain(next_sign).min())?;
        }
    }

    /// Returns whether one of them asks to stop.
    fn drain_signals(&self) -> io::Result<bool> {
        let mut stop = false;
        loop {
            // SAFETY: the buffer is a valid signalfd_siginfo and its size is given.
            let (n, signal) = unsafe {
                let mut info: libc::signalfd_siginfo = std::mem::zeroed();
                let size = size_of_val(&info);
                (
                    libc::read(self.signals.as_raw_fd(), (&raw mut info).cast(), size),
                    info.ssi_signo,
                )
            };
            if n > 0 {
                stop |= STOP_SIGNALS.contains(&(signal as i32));
                continue;
            }
            let error = io::Error::last_os_error();
            match error.kind() {
                io::ErrorKind::WouldBlock => return Ok(stop),
                io::ErrorKind::Interrupted => {}
                _ => return Err(error),
            }
        }
    }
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
            .chain(IGNORED_SIGNALS)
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
