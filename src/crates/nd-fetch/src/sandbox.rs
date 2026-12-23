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
use std::mem::offset_of;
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

/// How the kernel names the system calls of this program: the number of the architecture in ELF files, and two bits.
const ARCHITECTURE: Option<u32> = {
    const IS_64_BIT: u32 = 1 << 31;
    const IS_LITTLE_ENDIAN: u32 = 1 << 30;
    if cfg!(target_arch = "x86_64") {
        Some(libc::EM_X86_64 as u32 | IS_64_BIT | IS_LITTLE_ENDIAN)
    } else if cfg!(target_arch = "aarch64") {
        Some(libc::EM_AARCH64 as u32 | IS_64_BIT | IS_LITTLE_ENDIAN)
    } else if cfg!(all(target_arch = "arm", target_endian = "little")) {
        Some(libc::EM_ARM as u32 | IS_LITTLE_ENDIAN)
    } else if cfg!(target_arch = "x86") {
        Some(libc::EM_386 as u32 | IS_LITTLE_ENDIAN)
    } else {
        None
    }
};

/// Forbids new processes and namespaces to this thread and all that it starts. A downloader that was taken over could
/// otherwise leave a process behind that nobody finds: one that forks and ends all the time is gone whenever somebody
/// looks. It needs threads only. This is one more fence, so a kernel that does not have such filters is no reason to stop.
pub(crate) fn forbid_processes() {
    let Some(architecture) = ARCHITECTURE else {
        return;
    };
    const NEW: libc::c_int = libc::CLONE_NEWNS
        | libc::CLONE_NEWCGROUP
        | libc::CLONE_NEWUTS
        | libc::CLONE_NEWIPC
        | libc::CLONE_NEWUSER
        | libc::CLONE_NEWPID
        | libc::CLONE_NEWNET;
    /// The first number of the system calls for x32, which are the same ones again.
    const X32: u32 = 0x4000_0000;
    let load = |offset: usize| libc::sock_filter {
        code: (libc::BPF_LD | libc::BPF_W | libc::BPF_ABS) as u16,
        jt: 0,
        jf: 0,
        k: offset as u32,
    };
    let end = |k: u32| libc::sock_filter {
        code: (libc::BPF_RET | libc::BPF_K) as u16,
        jt: 0,
        jf: 0,
        k,
    };
    let error = |e: libc::c_int| end(libc::SECCOMP_RET_ERRNO | e as u32);
    // Leaves out the instruction after it if the test is true, or if it is false.
    let test = |kind: u32, k: u32, skip_if: bool| libc::sock_filter {
        code: (libc::BPF_JMP | kind | libc::BPF_K) as u16,
        jt: skip_if.into(),
        jf: (!skip_if).into(),
        k,
    };
    let is_other_call = |call: libc::c_long| test(libc::BPF_JEQ, call as u32, false);
    let mut filter = vec![
        load(offset_of!(libc::seccomp_data, arch)),
        test(libc::BPF_JEQ, architecture, true),
        error(libc::EPERM),
        load(offset_of!(libc::seccomp_data, nr)),
        test(libc::BPF_JGE, X32, false),
        error(libc::EPERM),
        // Its flags are in memory, where a filter cannot look. The C library then uses clone().
        is_other_call(libc::SYS_clone3),
        error(libc::ENOSYS),
    ];
    for call in [
        libc::SYS_unshare,
        libc::SYS_setns,
        #[cfg(not(target_arch = "aarch64"))]
        libc::SYS_fork,
        #[cfg(not(target_arch = "aarch64"))]
        libc::SYS_vfork,
    ] {
        filter.extend([is_other_call(call), error(libc::EPERM)]);
    }
    filter.extend([
        test(libc::BPF_JEQ, libc::SYS_clone as u32, true),
        end(libc::SECCOMP_RET_ALLOW),
        // The lower half of the flags.
        load(offset_of!(libc::seccomp_data, args)),
        test(libc::BPF_JSET, libc::CLONE_THREAD as u32, true),
        error(libc::EPERM),
        test(libc::BPF_JSET, NEW as u32, false),
        error(libc::EPERM),
        end(libc::SECCOMP_RET_ALLOW),
    ]);
    let program = libc::sock_fprog {
        len: filter.len() as u16,
        filter: filter.as_mut_ptr(),
    };
    // SAFETY: the kernel copies the filter during the call, which changes nothing else.
    #[allow(unsafe_code)]
    unsafe {
        libc::prctl(
            libc::PR_SET_SECCOMP,
            libc::SECCOMP_MODE_FILTER as libc::c_ulong,
            &raw const program,
            0,
            0,
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Each would fail in another way, or not at all, without the filter.
    #[test]
    #[allow(unsafe_code)]
    fn there_are_no_new_processes_or_namespaces() {
        if ARCHITECTURE.is_none() {
            return;
        }
        let error = |result: libc::c_long| {
            assert_eq!(result, -1);
            io::Error::last_os_error().raw_os_error().unwrap()
        };
        // A filter counts for one thread and those that it starts.
        std::thread::spawn(move || {
            set_no_new_privs(true).unwrap();
            forbid_processes();
            // SAFETY: none of these calls does anything, because their arguments are not valid.
            unsafe {
                assert_eq!(error(libc::unshare(0).into()), libc::EPERM);
                assert_eq!(error(libc::setns(-1, 0).into()), libc::EPERM);
                let nothing = std::ptr::null::<libc::c_void>();
                // These would work without the filter.
                let start = |call: &dyn Fn() -> libc::c_long| {
                    let result = call();
                    if result == 0 {
                        libc::_exit(0);
                    }
                    assert_eq!(error(result), libc::EPERM);
                };
                start(&|| libc::fork().into());
                #[cfg(not(target_arch = "aarch64"))]
                for call in [libc::SYS_fork, libc::SYS_vfork] {
                    start(&|| libc::syscall(call));
                }
                let flags = libc::SIGCHLD as libc::c_ulong;
                start(&|| {
                    libc::syscall(libc::SYS_clone, flags, nothing, nothing, nothing, nothing)
                });
                assert_eq!(
                    error(libc::syscall(libc::SYS_clone3, nothing, 0_usize)),
                    libc::ENOSYS
                );
                for flag in [
                    libc::CLONE_NEWNS,
                    libc::CLONE_NEWCGROUP,
                    libc::CLONE_NEWUTS,
                    libc::CLONE_NEWIPC,
                    libc::CLONE_NEWUSER,
                    libc::CLONE_NEWPID,
                    libc::CLONE_NEWNET,
                ] {
                    // A thread has to share its memory, so this is EINVAL without the filter.
                    let flags = (flag | libc::CLONE_THREAD) as libc::c_ulong;
                    let clone =
                        libc::syscall(libc::SYS_clone, flags, nothing, nothing, nothing, nothing);
                    assert_eq!(error(clone), libc::EPERM, "{flag:x}");
                }
            }
            assert_eq!(std::thread::spawn(|| 7).join().unwrap(), 7);
        })
        .join()
        .unwrap();
    }
}
