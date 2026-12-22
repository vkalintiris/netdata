// SPDX-License-Identifier: GPL-3.0-or-later

//! Starts the downloader without privileges, and lets it check that it has none.
//!
//! The parent sets up all of this between fork and exec: a session of its own, so that it cannot type into the
//! administrator's terminal; limits on file size, open files, memory and core dumps; no groups, the given user and
//! group, no capabilities in any set, and no way to get some through exec; and that it dies with the parent. It starts
//! in `/`, with an empty environment and nothing open but its two channels.

use rustix::event::{PollFd, PollFlags, Timespec, poll};
use rustix::io::Errno;
use rustix::net::{AddressFamily, Shutdown, SocketFlags, SocketType, shutdown, socketpair};
use rustix::pipe::{PipeFlags, pipe_with};
use rustix::process::{
    Gid, Pid, PidfdFlags, Resource, Rlimit, Signal, Uid, WaitOptions, geteuid, getrlimit, getuid,
    pidfd_open, pidfd_send_signal, set_parent_process_death_signal, setrlimit, setsid, waitpid,
};
use rustix::thread::{
    CapabilitySet, CapabilitySets, capabilities, clear_ambient_capability_set, no_new_privs,
    remove_capability_from_bounding_set, set_capabilities, set_no_new_privs, set_thread_groups,
    set_thread_res_gid, set_thread_res_uid,
};
use std::ffi::OsString;
use std::io;
use std::os::fd::OwnedFd;
use std::os::unix::process::{CommandExt, ExitStatusExt};
use std::path::Path;
use std::process::{Child, Command, ExitStatus, Stdio};
use std::time::{Duration, Instant};

/// Whom the downloader runs as. Best a user of its own: processes of the same user share limits, and a downloader that
/// was taken over could signal them.
#[derive(Clone, Copy, Debug)]
pub struct User {
    pub uid: u32,
    pub gid: u32,
}

/// Several times what a download takes. Threads that resolve names reserve much more than they use.
const MEMORY: u64 = 512 << 20;

const NO_CAPABILITIES: CapabilitySets = CapabilitySets {
    effective: CapabilitySet::empty(),
    permitted: CapabilitySet::empty(),
    inheritable: CapabilitySet::empty(),
};

/// How long to wait for the end of a child that was killed. It takes long only if the child waits for a disk.
const KILL_TIMEOUT: Duration = Duration::from_secs(10);

/// Killed when dropped.
pub(crate) struct Process {
    child: Child,
    /// Once it has ended. Then its number may belong to another process.
    status: Option<Option<ExitStatus>>,
    pidfd: Option<OwnedFd>,
    /// For the job. The child has the other end as its standard input.
    pub socket: OwnedFd,
    /// Its answers. The child has the other end as its standard output.
    pub pipe: OwnedFd,
}

/// `file_size` limits every single file that the child writes to.
pub(crate) fn start(
    program: &Path,
    args: &[OsString],
    user: User,
    file_size: u64,
    files: u64,
) -> io::Result<Process> {
    // A test may run this without being root. Then there is no other user to change to.
    let change_user = geteuid().is_root();
    if change_user && (user.uid == 0 || user.gid == 0) {
        return Err(io::Error::other("the downloader must not run as root"));
    }
    let flags = SocketFlags::CLOEXEC;
    let (socket, job) = socketpair(AddressFamily::UNIX, SocketType::STREAM, flags, None)?;
    // The child could otherwise send descriptors, which stay in the socket until we have to close them with it.
    shutdown(&socket, Shutdown::Read)?;
    let (pipe, answers) = pipe_with(PipeFlags::CLOEXEC)?;
    let mut command = Command::new(program);
    command
        .args(args)
        .env_clear()
        .current_dir("/")
        .stdin(job)
        .stdout(answers)
        // It has nothing to say that is safe to log.
        .stderr(Stdio::null());
    let limits = [
        (Resource::Fsize, file_size),
        (Resource::Nofile, files),
        (Resource::As, MEMORY),
        (Resource::Core, 0),
    ];
    let confine = move || {
        setsid()?;
        for (resource, limit) in limits {
            setrlimit(
                resource,
                Rlimit {
                    current: Some(limit),
                    maximum: Some(limit),
                },
            )?;
        }
        if change_user {
            for bit in 0..64 {
                match remove_capability_from_bounding_set(CapabilitySet::from_bits_retain(1 << bit))
                {
                    // The kernel does not know this one, so there are no more.
                    Err(Errno::INVAL) => break,
                    result => result?,
                }
            }
            let (uid, gid) = (Uid::from_raw(user.uid), Gid::from_raw(user.gid));
            set_thread_groups(&[])?;
            set_thread_res_gid(gid, gid, gid)?;
            set_thread_res_uid(uid, uid, uid)?;
        }
        match clear_ambient_capability_set() {
            // Before Linux 4.3 there is none.
            Ok(()) | Err(Errno::INVAL) => {}
            Err(e) => return Err(e.into()),
        }
        set_capabilities(None, NO_CAPABILITIES)?;
        set_no_new_privs(true)?;
        // After the change of user, which clears it.
        set_parent_process_death_signal(Some(Signal::KILL))?;
        Ok(())
    };
    // SAFETY: between fork and exec only system calls may be made, because other threads may have held locks. These are
    // plain system calls of rustix, which affect only the calling thread, on values that were copied into the closure.
    #[allow(unsafe_code)]
    unsafe {
        command.pre_exec(confine);
    }
    let child = command.spawn()?;
    Ok(Process {
        // The child waits for its job, so it still has its number. Before Linux 5.3 there are no such descriptors.
        pidfd: Pid::from_raw(child.id() as i32)
            .and_then(|pid| pidfd_open(pid, PidfdFlags::empty()).ok()),
        child,
        status: None,
        socket,
        pipe,
    })
}

impl Process {
    /// Waits until there is something to read, or its end, or the time is over.
    pub fn wait_readable(&self, time: Duration) -> io::Result<bool> {
        let time = Timespec {
            tv_sec: time.as_secs() as i64,
            tv_nsec: time.subsec_nanos().into(),
        };
        match poll(&mut [PollFd::new(&self.pipe, PollFlags::IN)], Some(&time)) {
            Ok(ready) => Ok(ready > 0),
            Err(Errno::INTR) => Ok(false),
            Err(e) => Err(e.into()),
        }
    }

    /// How it ended, if it has. The status is unknown if something else in this process collects all children.
    pub fn ended(&mut self) -> Option<Option<ExitStatus>> {
        if self.status.is_none() {
            // Not `Child::try_wait`: a child can make us its tracer, and then that takes a stop for the end.
            self.status = match waitpid(Pid::from_raw(self.child.id() as i32), WaitOptions::NOHANG)
            {
                Ok(Some((_, status))) if status.exited() || status.signaled() => {
                    Some(Some(ExitStatus::from_raw(status.as_raw())))
                }
                Ok(_) | Err(Errno::INTR) => None,
                Err(_) => Some(None),
            };
        }
        self.status
    }

    /// Whether it has ended within the time. If somebody else traces it, the kernel tells them first how, and us only
    /// when they are done.
    fn wait_for_end(&mut self, time: Duration) -> bool {
        const STEP: Timespec = Timespec {
            tv_sec: 0,
            tv_nsec: 5_000_000,
        };
        let end = Instant::now() + time;
        while self.ended().is_none() {
            let gone = match &self.pidfd {
                Some(pidfd) => poll(&mut [PollFd::new(pidfd, PollFlags::IN)], Some(&STEP)) == Ok(1),
                None => {
                    std::thread::sleep(Duration::from_millis(5));
                    false
                }
            };
            if gone {
                // Usually there is a status now.
                self.ended();
                return true;
            }
            if Instant::now() >= end {
                return false;
            }
        }
        true
    }
}

impl Drop for Process {
    fn drop(&mut self) {
        if self.ended().is_none() {
            let _ = match &self.pidfd {
                Some(pidfd) => pidfd_send_signal(pidfd, Signal::KILL).map_err(io::Error::from),
                None => self.child.kill(),
            };
            // Not for ever, or a child that cannot be killed would take us along.
            self.wait_for_end(KILL_TIMEOUT);
        }
    }
}

/// Whether this process is as harmless as [`start`] makes it. A mistake of whoever starts it must not go unnoticed.
pub(crate) fn is_confined() -> bool {
    // Exec has made the saved user the same as the effective one, so there is no way back to root either.
    !getuid().is_root()
        && !geteuid().is_root()
        && capabilities(None).is_ok_and(|sets| sets == NO_CAPABILITIES)
        && no_new_privs().unwrap_or(false)
        && getrlimit(Resource::Fsize).current.is_some()
}
