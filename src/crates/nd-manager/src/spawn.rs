// SPDX-License-Identifier: GPL-3.0-or-later

//! Starts one program as a given user with exactly the given capabilities.

use crate::caps::CapSet;
use crate::proto::{MAX_EXTRA_FDS, REQUEST_FDS};
use crate::sys::{CAP_HEADER, CapData, check, pipe, prctl, retry};
use std::ffi::CString;
use std::io;
use std::os::fd::{AsRawFd, BorrowedFd, FromRawFd, OwnedFd, RawFd};
use std::ptr;

pub struct Command<'a> {
    pub path: CString,
    pub argv: Vec<CString>,
    pub envp: Vec<CString>,
    pub real_uid: libc::uid_t,
    pub uid: libc::uid_t,
    pub gid: libc::gid_t,
    /// None keeps those of the manager, because only CAP_SETGID can set them.
    pub groups: Option<&'a [libc::gid_t]>,
    pub capabilities: CapSet,
    pub no_new_privs: bool,
    /// Lock SECBIT_NOROOT, left clear, so the program can prove its privileges came from us and not from its file. Set
    /// for setuid entries, which run without no_new_privs; see `nd_secure_getenv` on the plugin side.
    pub lock_securebits: bool,
    /// Whether the program and all it starts can never have more than `capabilities`.
    pub limit_children: bool,
    /// Where the program starts, if its user can enter it, and the root directory otherwise.
    pub directory: CString,
    /// The child gets these as descriptors 0, 1, 2 and so on, and no others.
    pub fds: Vec<BorrowedFd<'a>>,
}

/// The first number that is never one of the child's own descriptors.
const FIRST_SPARE_FD: RawFd = (REQUEST_FDS - 1 + MAX_EXTRA_FDS) as RawFd;

/// The lock bit of SECBIT_NOROOT. Fixed kernel ABI; the libc crate does not expose it.
const SECBIT_NOROOT_LOCKED: libc::c_ulong = 1 << 1;

pub struct Spawned {
    pub pid: libc::pid_t,
    /// Tells how the start went: see [`progress`]. Readable when there is something to know.
    pub report: OwnedFd,
}

pub enum Progress {
    /// Setup has not finished. It can take forever: the new user's other processes may stop the child before exec,
    /// and exec closes descriptors that came from the caller.
    Starting,
    Running,
    /// Nothing was started and the child is exiting.
    Failed(String),
}

const STAGES: [&str; 7] = [
    "descriptors",
    "session",
    "capability limits",
    "user",
    "capabilities",
    "parent",
    "exec",
];

/// Forks and returns at once. The caller must reap the child in every case.
///
/// The child makes only plain system calls on memory prepared before the fork, so other threads of this process do not
/// matter. If the calling thread ends, the child gets SIGTERM.
pub fn spawn(cmd: &Command) -> io::Result<Spawned> {
    let pointers = |list: &[CString]| -> Vec<*const libc::c_char> {
        list.iter()
            .map(|s| s.as_ptr())
            .chain([ptr::null()])
            .collect()
    };
    let argv = pointers(&cmd.argv);
    let envp = pointers(&cmd.envp);
    let (reader, low_writer) = pipe()?;
    // Keep the report pipe clear of the numbers the child's own descriptors are placed on.
    // SAFETY: the new descriptor is owned by nobody else.
    let writer = unsafe { OwnedFd::from_raw_fd(check(duplicate(low_writer.as_raw_fd()))?) };
    drop(low_writer);

    // SAFETY: getpid() has no preconditions; the child calls only async-signal-safe functions.
    let pid = unsafe {
        let parent = libc::getpid();
        let pid = check(libc::fork())?;
        if pid == 0 {
            run_child(cmd, &argv, &envp, writer.as_raw_fd(), parent)
        }
        pid
    };
    Ok(Spawned {
        pid,
        report: reader,
    })
}

pub fn progress(report: BorrowedFd) -> Progress {
    let mut message = [0u8; 5];
    // SAFETY: message is valid for writing.
    let n = retry(|| unsafe {
        check(libc::read(
            report.as_raw_fd(),
            message.as_mut_ptr().cast(),
            message.len(),
        ) as libc::c_int)
    });
    match n {
        // The pipe closes on exec.
        Ok(0) => Progress::Running,
        Ok(_) => {
            let stage = STAGES.get(message[0] as usize).unwrap_or(&"start");
            let errno = i32::from_ne_bytes([message[1], message[2], message[3], message[4]]);
            Progress::Failed(format!("{stage}: {}", io::Error::from_raw_os_error(errno)))
        }
        Err(_) => Progress::Starting,
    }
}

fn duplicate(fd: RawFd) -> RawFd {
    // SAFETY: this only creates a descriptor.
    unsafe { libc::fcntl(fd, libc::F_DUPFD_CLOEXEC, FIRST_SPARE_FD) }
}

unsafe fn run_child(
    cmd: &Command,
    argv: &[*const libc::c_char],
    envp: &[*const libc::c_char],
    report: RawFd,
    parent: libc::pid_t,
) -> ! {
    unsafe {
        let stage = match child_setup(cmd, parent) {
            Ok(()) => {
                libc::execve(cmd.path.as_ptr(), argv.as_ptr(), envp.as_ptr());
                6
            }
            Err(stage) => stage,
        };
        let errno = (*libc::__errno_location()).to_ne_bytes();
        let message = [stage, errno[0], errno[1], errno[2], errno[3]];
        libc::write(report, message.as_ptr().cast(), message.len());
        libc::_exit(127)
    }
}

unsafe fn child_setup(cmd: &Command, parent: libc::pid_t) -> Result<(), u8> {
    let step = |ok: bool, stage: u8| if ok { Ok(()) } else { Err(stage) };
    unsafe {
        step(place_descriptors(&cmd.fds), 0)?;

        // Its own process group, so stopping the program also stops what it left behind. Its own session, so it can
        // neither type into the manager's terminal nor join the group of another program.
        step(libc::setsid() >= 0, 1)?;
        // Ignored signals stay ignored across exec. The C library refuses the numbers it reserves, which is fine.
        for signal in 1..=64 {
            libc::signal(signal, libc::SIG_DFL);
        }

        if cmd.limit_children {
            for cap in 0..64 {
                let present = prctl(libc::PR_CAPBSET_READ, cap, 0);
                if present == 1 && !cmd.capabilities.contains(cap as u32) {
                    step(prctl(libc::PR_CAPBSET_DROP, cap, 0) == 0, 2)?;
                } else if present < 0 {
                    break;
                }
            }
        }

        step(prctl(libc::PR_SET_KEEPCAPS, 1, 0) == 0, 3)?;
        step(set_ids(cmd), 3)?;
        step(
            libc::chdir(cmd.directory.as_ptr()) == 0 || libc::chdir(c"/".as_ptr()) == 0,
            3,
        )?;

        // Mark the exec as privileged by us: lock SECBIT_NOROOT (left clear) while we still hold CAP_SETPCAP, before
        // capset drops it. A setuid entry runs without no_new_privs, so this is how it tells our start from an
        // unprivileged exec of a setuid file, whose securebits an attacker cannot set.
        if cmd.lock_securebits {
            let secbits = prctl(libc::PR_GET_SECUREBITS, 0, 0);
            step(
                secbits >= 0
                    && prctl(
                        libc::PR_SET_SECUREBITS,
                        secbits as libc::c_ulong | SECBIT_NOROOT_LOCKED,
                        0,
                    ) == 0,
                4,
            )?;
        }

        let bits = cmd.capabilities.bits();
        let half = |b: u64| CapData {
            effective: b as u32,
            permitted: b as u32,
            inheritable: b as u32,
        };
        let data = [half(bits), half(bits >> 32)];
        step(
            libc::syscall(libc::SYS_capset, &CAP_HEADER, data.as_ptr()) == 0,
            4,
        )?;
        // Uid 0 needs none: at exec it gets what the bounding set leaves. So it works on kernels without them.
        let ambient = (0..64).filter(|cap| cmd.uid != 0 && cmd.capabilities.contains(*cap));
        for cap in ambient {
            step(
                prctl(
                    libc::PR_CAP_AMBIENT,
                    libc::PR_CAP_AMBIENT_RAISE as _,
                    cap as _,
                ) == 0,
                4,
            )?;
        }
        if cmd.no_new_privs {
            step(prctl(libc::PR_SET_NO_NEW_PRIVS, 1, 0) == 0, 4)?;
        }

        // A manager that was killed cannot stop its programs, and the next one would start them a second time. The
        // kernel forgets this when the real and effective users differ; those programs end when their caller does.
        step(prctl(libc::PR_SET_PDEATHSIG, libc::SIGTERM as _, 0) == 0, 5)?;
        step(libc::getppid() == parent, 5)?;

        let mut empty = std::mem::zeroed();
        libc::sigemptyset(&mut empty);
        step(
            libc::sigprocmask(libc::SIG_SETMASK, &empty, ptr::null_mut()) == 0,
            1,
        )
    }
}

/// Gives the descriptors the numbers 0, 1, 2 and so on, and keeps those open across exec.
fn place_descriptors(fds: &[BorrowedFd]) -> bool {
    let mut spare = [-1; FIRST_SPARE_FD as usize];
    if fds.len() > spare.len() {
        return false;
    }
    // Move all of them out of the way first: any may already have the number another one needs, or its own.
    for (slot, fd) in spare.iter_mut().zip(fds) {
        *slot = duplicate(fd.as_raw_fd());
        if *slot < 0 {
            return false;
        }
    }
    let mut targets = spare.iter().take(fds.len()).zip(0..);
    // SAFETY: only the child between fork and exec calls this, and nothing in it uses the old descriptors any more.
    targets.all(|(fd, target)| unsafe { libc::dup2(*fd, target) } >= 0)
}

/// Changes the ids of the calling thread with plain system calls. The C library's functions change every thread it
/// knows of, and after a fork it still knows those of the parent.
unsafe fn set_ids(cmd: &Command) -> bool {
    // The plain numbers are the old 16-bit calls on these.
    #[cfg(not(any(target_arch = "x86", target_arch = "arm")))]
    use libc::{SYS_setresgid as SETRESGID, SYS_setresuid as SETRESUID};
    #[cfg(any(target_arch = "x86", target_arch = "arm"))]
    use libc::{SYS_setresgid32 as SETRESGID, SYS_setresuid32 as SETRESUID};
    unsafe {
        cmd.groups.is_none_or(|groups| set_groups(groups))
            && libc::syscall(SETRESGID, cmd.gid, cmd.gid, cmd.gid) == 0
            && libc::syscall(SETRESUID, cmd.real_uid, cmd.uid, cmd.uid) == 0
    }
}

/// As [`set_ids`], for the real ids alone.
pub unsafe fn set_real_ids(uid: libc::uid_t, gid: libc::gid_t) -> bool {
    #[cfg(not(any(target_arch = "x86", target_arch = "arm")))]
    use libc::{SYS_setresgid as SETRESGID, SYS_setresuid as SETRESUID};
    #[cfg(any(target_arch = "x86", target_arch = "arm"))]
    use libc::{SYS_setresgid32 as SETRESGID, SYS_setresuid32 as SETRESUID};
    let same = libc::uid_t::MAX;
    unsafe {
        libc::syscall(SETRESGID, gid, same, same) == 0
            && libc::syscall(SETRESUID, uid, same, same) == 0
    }
}

/// As [`set_ids`], for the groups alone.
pub unsafe fn set_groups(groups: &[libc::gid_t]) -> bool {
    #[cfg(not(any(target_arch = "x86", target_arch = "arm")))]
    use libc::SYS_setgroups as SETGROUPS;
    #[cfg(any(target_arch = "x86", target_arch = "arm"))]
    use libc::SYS_setgroups32 as SETGROUPS;
    unsafe { libc::syscall(SETGROUPS, groups.len(), groups.as_ptr()) == 0 }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn descriptors_that_have_each_others_numbers() {
        // SAFETY: the child makes only system calls. It replaces descriptors of its own.
        let status = unsafe {
            let pid = libc::fork();
            if pid == 0 {
                let wanted = [5, 3, 0, 1, 4];
                let made = [121, 122, 123, 124, 125].map(|fd| {
                    let counter = libc::eventfd(fd as u32, libc::EFD_CLOEXEC | libc::EFD_NONBLOCK);
                    libc::dup3(counter, fd, libc::O_CLOEXEC)
                });
                for (from, to) in made.iter().zip(wanted) {
                    libc::dup3(*from, to, libc::O_CLOEXEC);
                }
                let fds = wanted.map(|fd| BorrowedFd::borrow_raw(fd));
                let placed = place_descriptors(&fds);
                let right = (0..5).all(|fd| {
                    let mut value = 0u64;
                    libc::read(fd, (&raw mut value).cast(), 8);
                    value == 121 + fd as u64 && libc::fcntl(fd, libc::F_GETFD) == 0
                });
                libc::_exit((!placed || !right) as i32);
            }
            let mut status = -1;
            libc::waitpid(pid, &mut status, 0);
            status
        };
        assert_eq!(status, 0);
    }
}
