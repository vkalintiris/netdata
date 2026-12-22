// SPDX-License-Identifier: GPL-3.0-or-later

//! The privileged event loop: serves start requests, reports exits and stops programs.
//!
//! It is single-threaded, does no network or disk I/O beyond starting programs, and never waits for a peer.

use crate::policy::{Policy, Program, RunAs};
use crate::proto::{CHANNEL_ENV, CHANNEL_FD, MAX_REQUEST, REQUEST_FDS, Request, Status};
use crate::spawn::{Command, spawn};
use crate::sys::{check, recv_packet, retry, socketpair};
use std::collections::BTreeMap;
use std::ffi::CString;
use std::io::{self, Write};
use std::os::fd::{AsFd, AsRawFd, FromRawFd, OwnedFd};
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::MetadataExt;
use std::os::unix::net::UnixStream;
use std::path::Path;
use std::time::{Duration, Instant};

pub struct Account {
    pub uid: libc::uid_t,
    pub gid: libc::gid_t,
    pub groups: Vec<libc::gid_t>,
}

pub struct Config {
    pub policy: Policy,
    pub netdata: Account,
    /// The environment every program starts with.
    pub env: BTreeMap<String, String>,
    pub stop_grace: Duration,
}

struct Child {
    program: String,
    status: Option<UnixStream>,
    channel: Option<OwnedFd>,
    stopping: Stop,
}

#[derive(PartialEq)]
enum Stop {
    No,
    KillAt(Instant),
    Killed,
}

pub struct Launcher {
    config: Config,
    signals: OwnedFd,
    children: BTreeMap<libc::pid_t, Child>,
}

impl Launcher {
    /// Blocks SIGCHLD and SIGTERM for this process and receives them as events instead.
    pub fn new(config: Config) -> io::Result<Self> {
        // SAFETY: the signal set is initialised before use and the new descriptor is owned by nobody else.
        let signals = unsafe {
            let mut set = std::mem::zeroed();
            libc::sigemptyset(&mut set);
            libc::sigaddset(&mut set, libc::SIGCHLD);
            libc::sigaddset(&mut set, libc::SIGTERM);
            check(libc::sigprocmask(
                libc::SIG_BLOCK,
                &set,
                std::ptr::null_mut(),
            ))?;
            OwnedFd::from_raw_fd(check(libc::signalfd(
                -1,
                &set,
                libc::SFD_CLOEXEC | libc::SFD_NONBLOCK,
            ))?)
        };
        Ok(Self {
            config,
            signals,
            children: BTreeMap::new(),
        })
    }

    /// Starts a program on the manager's own behalf.
    pub fn start(&mut self, request: &Request, stdio: [OwnedFd; 3]) -> Result<libc::pid_t, String> {
        self.launch(request, &stdio, None)
    }

    /// Runs until `root` exits or SIGTERM arrives, then stops everything. Returns the wait status of `root`.
    pub fn run(&mut self, root: libc::pid_t) -> io::Result<i32> {
        let mut root_status = None;
        let mut shutting_down = false;
        loop {
            let events = self.wait()?;
            if events.signals {
                shutting_down |= self.drain_signals()?;
                self.reap(root, &mut root_status)?;
            }
            for pid in events.requests {
                self.serve(pid);
            }
            for pid in events.stops {
                self.stop(pid);
            }
            self.kill_overdue();

            if shutting_down {
                // The Agent stops its own plugins, so it goes first and the rest follow once it has gone.
                self.stop(root);
            }
            if let Some(status) = root_status {
                if self.children.is_empty() {
                    return Ok(status);
                }
                for pid in self.children.keys().copied().collect::<Vec<_>>() {
                    self.stop(pid);
                }
            }
        }
    }

    fn wait(&self) -> io::Result<Events> {
        let entry = |fd: i32, events| libc::pollfd {
            fd,
            events,
            revents: 0,
        };
        let mut fds = vec![entry(self.signals.as_raw_fd(), libc::POLLIN)];
        let mut owners = Vec::new();
        for (pid, child) in &self.children {
            if let Some(channel) = &child.channel {
                fds.push(entry(channel.as_raw_fd(), libc::POLLIN));
                owners.push((*pid, false));
            }
            if let (Some(status), Stop::No) = (&child.status, &child.stopping) {
                fds.push(entry(status.as_raw_fd(), libc::POLLIN | libc::POLLRDHUP));
                owners.push((*pid, true));
            }
        }
        let timeout = self
            .children
            .values()
            .filter_map(|c| {
                if let Stop::KillAt(at) = c.stopping {
                    Some(at)
                } else {
                    None
                }
            })
            .min()
            .map_or(-1, |at| {
                at.saturating_duration_since(Instant::now()).as_millis() as i32 + 1
            });
        // SAFETY: fds is a valid array for the length given.
        retry(|| unsafe { check(libc::poll(fds.as_mut_ptr(), fds.len() as _, timeout)) })?;

        let mut events = Events {
            signals: fds[0].revents != 0,
            requests: Vec::new(),
            stops: Vec::new(),
        };
        for (fd, (pid, is_status)) in fds[1..].iter().zip(owners) {
            if fd.revents != 0 {
                if is_status {
                    &mut events.stops
                } else {
                    &mut events.requests
                }
                .push(pid);
            }
        }
        Ok(events)
    }

    /// Returns whether SIGTERM was received.
    fn drain_signals(&self) -> io::Result<bool> {
        let mut terminate = false;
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
                terminate |= signal == libc::SIGTERM as u32;
                continue;
            }
            let error = io::Error::last_os_error();
            match error.kind() {
                io::ErrorKind::WouldBlock => return Ok(terminate),
                io::ErrorKind::Interrupted => {}
                _ => return Err(error),
            }
        }
    }

    fn reap(&mut self, root: libc::pid_t, root_status: &mut Option<i32>) -> io::Result<()> {
        loop {
            // Look before reaping: until then the pid, and so its process group, cannot be reused.
            // SAFETY: siginfo_t is plain data the kernel fills in.
            let pid = unsafe {
                let mut info: libc::siginfo_t = std::mem::zeroed();
                let flags = libc::WEXITED | libc::WNOHANG | libc::WNOWAIT;
                match retry(|| check(libc::waitid(libc::P_ALL, 0, &mut info, flags))) {
                    Err(e) if e.raw_os_error() == Some(libc::ECHILD) => return Ok(()),
                    other => other?,
                };
                info.si_pid()
            };
            if pid == 0 {
                return Ok(());
            }
            if self.children.contains_key(&pid) {
                signal_group(pid, libc::SIGKILL);
            }
            let mut wait_status = 0;
            // SAFETY: wait_status is valid for writing.
            retry(|| unsafe { check(libc::waitpid(pid, &mut wait_status, 0)) })?;
            if let Some(child) = self.children.remove(&pid) {
                if let Some(status) = &child.status {
                    report(status, &Status::Exited { wait_status });
                }
            }
            if pid == root {
                *root_status = Some(wait_status);
            }
        }
    }

    /// Handles one request from the channel of `pid`.
    fn serve(&mut self, pid: libc::pid_t) {
        let Some(child) = self.children.get_mut(&pid) else {
            return;
        };
        let Some(channel) = &child.channel else {
            return;
        };
        let mut buf = vec![0; MAX_REQUEST];
        let packet = match recv_packet(channel.as_fd(), &mut buf) {
            Ok(packet) if packet.len > 0 => packet,
            Err(e) if e.kind() == io::ErrorKind::WouldBlock => return,
            _ => {
                child.channel = None;
                return;
            }
        };
        let caller = child.program.clone();
        // Without exactly the expected descriptors there is nowhere to report to; dropping them tells the caller.
        let truncated = packet.truncated;
        let Ok([stdin, stdout, stderr, status]) = <[OwnedFd; REQUEST_FDS]>::try_from(packet.fds)
        else {
            return;
        };
        let status = UnixStream::from(status);
        if status.set_nonblocking(true).is_err() {
            return;
        }
        let result = if truncated {
            Err("the request is too large".to_string())
        } else {
            serde_json::from_slice::<Request>(&buf[..packet.len])
                .map_err(|e| format!("malformed request: {e}"))
                .and_then(|request| {
                    self.authorize(&caller, &request)?;
                    let status = status.try_clone().map_err(|e| e.to_string())?;
                    self.launch(&request, &[stdin, stdout, stderr], Some(status))
                })
        };
        match result {
            Ok(pid) => report(&status, &Status::Started { pid }),
            Err(reason) => report(&status, &Status::Refused { reason }),
        }
    }

    fn authorize(&self, caller: &str, request: &Request) -> Result<(), String> {
        let allowed = self
            .config
            .policy
            .programs
            .get(caller)
            .is_some_and(|p| p.may_start.contains(&request.program));
        if allowed {
            Ok(())
        } else {
            Err(format!("'{caller}' may not start '{}'", request.program))
        }
    }

    fn launch(
        &mut self,
        request: &Request,
        stdio: &[OwnedFd; 3],
        status: Option<UnixStream>,
    ) -> Result<libc::pid_t, String> {
        let name = &request.program;
        let program = self
            .config
            .policy
            .programs
            .get(name)
            .ok_or_else(|| format!("unknown program '{name}'"))?;
        if request.args.len() > program.max_args {
            return Err(format!(
                "'{name}' takes at most {} arguments",
                program.max_args
            ));
        }
        check_ownership(&program.path)?;

        let (ours, theirs) = if program.may_start.is_empty() {
            (None, None)
        } else {
            let (a, b) = socketpair(libc::SOCK_SEQPACKET).map_err(|e| e.to_string())?;
            (Some(a), Some(b))
        };
        let path = CString::new(program.path.as_os_str().as_bytes()).map_err(|e| e.to_string())?;
        let mut argv = vec![path.clone()];
        for arg in &request.args {
            argv.push(
                CString::new(arg.as_str())
                    .map_err(|_| "an argument contains a NUL byte".to_string())?,
            );
        }
        let account = &self.config.netdata;
        let (real_uid, uid, gid) = match program.user {
            RunAs::Netdata => (account.uid, account.uid, account.gid),
            RunAs::Root => (0, 0, 0),
            RunAs::Setuid => (account.uid, 0, account.gid),
        };
        let command = Command {
            path,
            argv,
            envp: self.environment(program, request, theirs.is_some())?,
            real_uid,
            uid,
            gid,
            groups: if program.user == RunAs::Root {
                &[]
            } else {
                &account.groups
            },
            capabilities: program.capabilities,
            stdio: [stdio[0].as_fd(), stdio[1].as_fd(), stdio[2].as_fd()],
            channel: theirs.as_ref().map(|fd| fd.as_fd()),
        };
        let pid = spawn(&command).map_err(|e| format!("cannot start '{name}': {e}"))?;
        self.children.insert(
            pid,
            Child {
                program: name.clone(),
                status,
                channel: ours,
                stopping: Stop::No,
            },
        );
        Ok(pid)
    }

    fn environment(
        &self,
        program: &Program,
        request: &Request,
        channel: bool,
    ) -> Result<Vec<CString>, String> {
        let mut env = self.config.env.clone();
        for (name, value) in &request.env {
            if !program.caller_env.contains(name) {
                return Err(format!("'{}' may not be given '{name}'", request.program));
            }
            env.insert(name.clone(), value.clone());
        }
        env.remove(CHANNEL_ENV);
        if channel {
            env.insert(CHANNEL_ENV.to_string(), CHANNEL_FD.to_string());
        }
        env.iter()
            .map(|(k, v)| {
                CString::new(format!("{k}={v}")).map_err(|_| format!("'{k}' contains a NUL byte"))
            })
            .collect()
    }

    fn stop(&mut self, pid: libc::pid_t) {
        if let Some(child) = self.children.get_mut(&pid) {
            if child.stopping == Stop::No {
                signal_group(pid, libc::SIGTERM);
                child.stopping = Stop::KillAt(Instant::now() + self.config.stop_grace);
            }
        }
    }

    fn kill_overdue(&mut self) {
        let now = Instant::now();
        for (pid, child) in &mut self.children {
            if matches!(child.stopping, Stop::KillAt(at) if at <= now) {
                signal_group(*pid, libc::SIGKILL);
                child.stopping = Stop::Killed;
            }
        }
    }
}

struct Events {
    signals: bool,
    requests: Vec<libc::pid_t>,
    stops: Vec<libc::pid_t>,
}

/// Only called for children not reaped yet, whose pid cannot have been reused.
fn signal_group(pid: libc::pid_t, signal: libc::c_int) {
    // SAFETY: kill() has no memory effects. It fails only if the group is already gone.
    unsafe { libc::kill(-pid, signal) };
}

/// The socket is non-blocking: a caller that does not read its status cannot stall the manager.
fn report(mut socket: &UnixStream, status: &Status) {
    let mut line = serde_json::to_vec(status).expect("a status is always valid JSON");
    line.push(b'\n');
    let _ = socket.write_all(&line);
}

/// A file someone other than root can replace must not be run with privileges.
fn check_ownership(path: &Path) -> Result<(), String> {
    let real = path
        .canonicalize()
        .map_err(|e| format!("{}: {e}", path.display()))?;
    for part in real.ancestors() {
        let meta = part
            .symlink_metadata()
            .map_err(|e| format!("{}: {e}", part.display()))?;
        let sticky_dir = meta.is_dir() && meta.mode() & 0o1000 != 0;
        if meta.uid() != 0 || (meta.mode() & 0o022 != 0 && !sticky_dir) {
            return Err(format!(
                "{} can be changed by users other than root",
                part.display()
            ));
        }
    }
    Ok(())
}
