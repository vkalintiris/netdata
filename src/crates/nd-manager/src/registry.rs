// SPDX-License-Identifier: GPL-3.0-or-later

//! The programs that exist, shared by the threads that start them and the one that reaps them.
//!
//! Every signal is sent, and every program reaped, with the registry locked. So a pid found here belongs to a program
//! that was not reaped, and neither it nor its process group can have been reused. Nothing blocks while it is locked.

use crate::launcher::Config;
use crate::orphans;
use crate::policy::{Available, Program};
use crate::sys::{bounding_set, check, retry};
use std::collections::{BTreeMap, BTreeSet};
use std::io;
use std::sync::atomic::{AtomicI32, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant};

/// Identifies a program for as long as the manager runs, unlike a pid.
pub type Id = u64;

/// How long a killed program may take to go. One that is stuck in the kernel never does.
pub const KILL_WAIT: Duration = Duration::from_secs(5);

/// Interrupts the wait of a channel thread. Ignored by default, so a stray one does nothing anywhere else.
pub const WAKE_SIGNAL: libc::c_int = libc::SIGURG;

pub struct Shared {
    pub config: Config,
    pub available: Available,
    registry: Mutex<Registry>,
}

impl Shared {
    /// `foreign` are the children that are none of the launcher's business.
    pub fn new(config: Config, available: Available, foreign: BTreeSet<libc::pid_t>) -> Arc<Self> {
        let registry = Registry {
            foreign,
            manager_limit: bounding_set(),
            ..Registry::default()
        };
        Arc::new(Self {
            config,
            available,
            registry: Mutex::new(registry),
        })
    }

    /// A thread that panicked must not take the others with it, and no update here is left half done by one.
    pub fn registry(&self) -> MutexGuard<'_, Registry> {
        self.registry.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

#[derive(Default)]
pub struct Registry {
    /// Nothing starts any more.
    pub closing: bool,
    last_id: Id,
    children: BTreeMap<Id, Child>,
    /// Channel threads by the program they serve. One can outlive its program.
    channels: BTreeMap<String, usize>,
    /// Children of this process that are none of the launcher's business.
    foreign: BTreeSet<libc::pid_t>,
    /// The bounding set of this process.
    manager_limit: u64,
}

pub struct Child {
    pub pid: libc::pid_t,
    pub program: String,
    /// Who asked for it, and where to report its exit.
    pub caller: Option<(Id, Arc<Inbox>)>,
    /// The inbox of the thread that serves its own channel.
    pub channel: Option<Arc<Inbox>>,
    /// How long it gets to exit. Without one, only a service manager ends the wait.
    pub grace: Option<Duration>,
    pub stop: Stop,
}

#[derive(Clone, Copy, PartialEq)]
pub enum Stop {
    No,
    /// Asked to exit, with no limit.
    Asked,
    KillAt(Instant),
    Killed(Instant),
    /// Killed long ago and still there.
    Stuck,
}

impl Registry {
    /// Whether `caller` may start one more of `name` now.
    pub fn admit(
        &self,
        name: &str,
        program: &Program,
        caller: Option<(Id, &Program)>,
    ) -> Result<(), String> {
        if self.closing {
            return Err("the manager is stopping".into());
        }
        let running = self.children.values().filter(|c| c.program == name).count();
        let channels = self.channels.get(name).copied().unwrap_or(0);
        if running.max(channels) >= program.max_running {
            return Err(format!(
                "'{name}' already runs {} times",
                program.max_running
            ));
        }
        if let Some((id, policy)) = caller {
            if !self.children.contains_key(&id) {
                return Err("the caller has exited".into());
            }
            let children = self.children.values();
            let started = children.filter(|c| c.started_by(id)).count();
            if started >= policy.max_children {
                return Err(format!("the caller already runs {started} programs"));
            }
        }
        Ok(())
    }

    pub fn insert(&mut self, child: Child) -> Id {
        self.last_id += 1;
        self.children.insert(self.last_id, child);
        self.last_id
    }

    /// Leaves a child alone that the launcher did not start.
    pub fn spare(&mut self, pid: libc::pid_t) {
        self.foreign.insert(pid);
    }

    /// How many programs are still worth waiting for.
    pub fn running(&self) -> usize {
        let children = self.children.values();
        children.filter(|c| c.stop != Stop::Stuck).count()
    }

    /// Asks a program to exit. Returns when it will be killed if it has not, unless it has no limit.
    pub fn stop(&mut self, id: Id) -> Option<Instant> {
        self.children.get_mut(&id).and_then(Child::stop)
    }

    /// Gives a program that has no limit one from now on.
    pub fn limit(&mut self, id: Id, limit: Duration) {
        if let Some(child) = self.children.get_mut(&id)
            && matches!(child.stop, Stop::No | Stop::Asked)
        {
            child.stop = Stop::KillAt(Instant::now() + limit);
        }
    }

    /// Once the first program has gone, so all others that nobody asked for are questions to it.
    pub fn stop_all(&mut self) {
        for child in self.children.values_mut() {
            if child.caller.is_none() && !matches!(child.stop, Stop::Killed(_) | Stop::Stuck) {
                signal_group(child.pid, libc::SIGKILL);
                child.stop = Stop::Killed(Instant::now() + KILL_WAIT);
            }
            child.stop();
        }
    }

    pub fn kill(&mut self, id: Id) {
        if let Some(child) = self.children.get_mut(&id) {
            signal_group(child.pid, libc::SIGKILL);
            child.stop = Stop::Killed(Instant::now() + KILL_WAIT);
        }
    }

    /// Kills what had its time to exit.
    pub fn expire(&mut self, now: Instant) {
        for child in self.children.values_mut() {
            match child.stop {
                Stop::KillAt(at) if at <= now => {
                    signal_group(child.pid, libc::SIGKILL);
                    child.stop = Stop::Killed(now + KILL_WAIT);
                }
                Stop::Killed(at) if at <= now => {
                    crate::log(&format!(
                        "'{}' (pid {}) was killed but does not exit",
                        child.program, child.pid
                    ));
                    child.stop = Stop::Stuck;
                }
                _ => {}
            }
        }
    }

    /// When expire() has something to do.
    pub fn next_deadline(&self) -> Option<Instant> {
        let children = self.children.values();
        children
            .filter_map(|c| match c.stop {
                Stop::KillAt(at) | Stop::Killed(at) => Some(at),
                Stop::No | Stop::Asked | Stop::Stuck => None,
            })
            .min()
    }

    /// Collects every child of this process that has exited, and stops what those had started.
    pub fn reap(&mut self) -> io::Result<Vec<(Id, i32)>> {
        let mut exits = Vec::new();
        let mut any = false;
        while let Some(pid) = exited_child()? {
            let known = self.children.iter().find(|(_, c)| c.pid == pid);
            let id = known.map(|(id, _)| *id);
            if id.is_some() {
                // Before reaping, while the process group still has its number for certain.
                signal_group(pid, libc::SIGKILL);
            }
            let mut wait_status = 0;
            // SAFETY: wait_status is valid for writing.
            let reaped =
                retry(|| unsafe { check(libc::waitpid(pid, &mut wait_status, libc::WNOHANG)) })?;
            if reaped == 0 {
                break;
            }
            any = true;
            self.foreign.remove(&pid);
            let Some((id, child)) = id.and_then(|id| Some((id, self.children.remove(&id)?))) else {
                continue;
            };
            if let Some((_, inbox)) = &child.caller {
                inbox.exited(id, wait_status);
            }
            if let Some(inbox) = &child.channel {
                inbox.close();
            }
            // Not left to its channel thread, which the caller may have managed to block.
            for orphan in self.children.values_mut().filter(|c| c.started_by(id)) {
                orphan.stop();
            }
            exits.push((id, wait_status));
        }
        if any {
            self.kill_orphans();
        }
        Ok(exits)
    }

    /// Kills what kept the privileges of a program that is gone. Returns how many there were. The exit of each brings
    /// a SIGCHLD, and then its own children are found.
    pub fn kill_orphans(&self) -> usize {
        self.kill_unknown(|pid| orphans::has_our_privileges(pid, self.manager_limit))
    }

    /// Also kills what runs as the user of the Agent. One that has just ended counts too: it may have started another.
    pub fn kill_leftovers(&self, uid: libc::uid_t) -> usize {
        self.kill_unknown(|pid| {
            orphans::has_our_privileges(pid, self.manager_limit)
                || orphans::runs_as(pid, uid)
                || orphans::is_zombie(pid as u32)
        })
    }

    fn kill_unknown(&self, is_ours: impl Fn(libc::pid_t) -> bool) -> usize {
        let known: BTreeSet<_> = self.children.values().map(|c| c.pid).collect();
        let children = orphans::children();
        let orphans = children
            .iter()
            .filter(|pid| !known.contains(pid) && !self.foreign.contains(pid))
            .filter(|pid| is_ours(**pid));
        orphans
            // SAFETY: kill() has no memory effects. Only this thread reaps, so the pid still belongs to that child.
            .inspect(|pid| _ = unsafe { libc::kill(**pid, libc::SIGKILL) })
            .count()
    }
}

impl Child {
    fn started_by(&self, id: Id) -> bool {
        self.caller
            .as_ref()
            .is_some_and(|(caller, _)| *caller == id)
    }

    fn stop(&mut self) -> Option<Instant> {
        if self.stop == Stop::No {
            signal_group(self.pid, libc::SIGTERM);
            self.stop = match self.grace {
                Some(grace) => Stop::KillAt(Instant::now() + grace),
                None => Stop::Asked,
            };
        }
        match self.stop {
            Stop::KillAt(at) => Some(at),
            _ => None,
        }
    }
}

/// A child that has exited and was not reaped, without reaping it.
fn exited_child() -> io::Result<Option<libc::pid_t>> {
    // SAFETY: siginfo_t is plain data the kernel fills in.
    unsafe {
        let mut info: libc::siginfo_t = std::mem::zeroed();
        let flags = libc::WEXITED | libc::WNOHANG | libc::WNOWAIT;
        match retry(|| check(libc::waitid(libc::P_ALL, 0, &mut info, flags))) {
            Err(e) if e.raw_os_error() == Some(libc::ECHILD) => return Ok(None),
            other => other?,
        };
        Ok(Some(info.si_pid()).filter(|pid| *pid != 0))
    }
}

/// Only for children not reaped yet, with the registry locked.
fn signal_group(pid: libc::pid_t, signal: libc::c_int) {
    // SAFETY: kill() has no memory effects.
    unsafe {
        if libc::kill(-pid, signal) != 0 {
            // A child that was just forked has no group yet, and no children either.
            libc::kill(pid, signal);
        }
    }
}

/// Holds one of a program's places for a channel thread, until the thread ends.
pub struct ChannelSlot {
    shared: Arc<Shared>,
    program: String,
}

impl ChannelSlot {
    /// The registry must not be locked by this thread.
    pub fn new(shared: &Arc<Shared>, program: &str) -> Self {
        let mut registry = shared.registry();
        *registry.channels.entry(program.into()).or_default() += 1;
        Self {
            shared: shared.clone(),
            program: program.into(),
        }
    }
}

impl Drop for ChannelSlot {
    fn drop(&mut self) {
        if let Some(count) = self.shared.registry().channels.get_mut(&self.program) {
            *count -= 1;
        }
    }
}

/// What the main thread tells a channel thread.
#[derive(Default)]
pub struct Inbox {
    news: Mutex<News>,
    /// The thread to wake, once it runs.
    thread: AtomicI32,
}

#[derive(Default)]
pub struct News {
    pub exits: Vec<(Id, i32)>,
    /// The program this thread serves has exited.
    pub closed: bool,
}

impl Inbox {
    fn news(&self) -> MutexGuard<'_, News> {
        self.news.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn exited(&self, id: Id, wait_status: i32) {
        self.news().exits.push((id, wait_status));
        self.wake();
    }

    pub fn close(&self) {
        self.news().closed = true;
        self.wake();
    }

    /// Makes the calling thread the one to wake. It must have [`WAKE_SIGNAL`] blocked, except while it waits.
    pub fn attach(&self) {
        // SAFETY: gettid() has no preconditions.
        let thread = unsafe { libc::syscall(libc::SYS_gettid) } as i32;
        self.thread.store(thread, Ordering::SeqCst);
    }

    /// Takes the exits. Whether the channel is closed stays set.
    pub fn take(&self) -> News {
        let mut news = self.news();
        News {
            exits: std::mem::take(&mut news.exits),
            closed: news.closed,
        }
    }

    /// A blocked signal stays pending, so a wait that starts after this returns at once.
    fn wake(&self) {
        let thread = self.thread.load(Ordering::SeqCst);
        if thread != 0 {
            // SAFETY: this reaches only threads of this process, and the signal does nothing to a wrong one.
            unsafe { libc::syscall(libc::SYS_tgkill, libc::getpid(), thread, WAKE_SIGNAL) };
        }
    }
}
