// SPDX-License-Identifier: GPL-3.0-or-later

//! Starts one program as a given user with exactly the given capabilities.

use crate::caps::CapSet;
use crate::proto::CHANNEL_FD;
use crate::sys::{check, pipe, retry};
use std::ffi::CString;
use std::io::{self, Read};
use std::os::fd::{AsRawFd, BorrowedFd, FromRawFd, OwnedFd, RawFd};
use std::ptr;

pub struct Command<'a> {
    pub path: CString,
    pub argv: Vec<CString>,
    pub envp: Vec<CString>,
    pub real_uid: libc::uid_t,
    pub uid: libc::uid_t,
    pub gid: libc::gid_t,
    pub groups: &'a [libc::gid_t],
    pub capabilities: CapSet,
    pub stdio: [BorrowedFd<'a>; 3],
    pub channel: Option<BorrowedFd<'a>>,
}

const STAGES: [&str; 6] = [
    "descriptors",
    "process group",
    "capability limits",
    "user",
    "capabilities",
    "exec",
];

#[repr(C)]
struct CapHeader {
    version: u32,
    pid: libc::c_int,
}

#[repr(C)]
#[derive(Clone, Copy)]
struct CapData {
    effective: u32,
    permitted: u32,
    inheritable: u32,
}

const CAPABILITY_VERSION_3: u32 = 0x2008_0522;

/// Returns the pid once the program is running, so an error means nothing was started.
///
/// The process must be single-threaded: the child only makes system calls between fork and exec, but a lock held by
/// another thread at fork time would still be a hazard for the parent's own allocations in it.
pub fn spawn(cmd: &Command) -> io::Result<libc::pid_t> {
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
    let writer = unsafe {
        OwnedFd::from_raw_fd(check(libc::fcntl(
            low_writer.as_raw_fd(),
            libc::F_DUPFD_CLOEXEC,
            CHANNEL_FD + 1,
        ))?)
    };
    drop(low_writer);

    // SAFETY: the child calls only async-signal-safe functions on memory prepared before the fork.
    let pid = unsafe { check(libc::fork())? };
    if pid == 0 {
        // SAFETY: as above; run_child() never returns.
        unsafe { run_child(cmd, &argv, &envp, writer.as_raw_fd()) }
    }
    drop(writer);

    let mut report = Vec::new();
    std::fs::File::from(reader).read_to_end(&mut report)?;
    if report.is_empty() {
        return Ok(pid);
    }
    // SAFETY: the failed child exits by itself and only this process reaps it.
    let _ = retry(|| unsafe { check(libc::waitpid(pid, ptr::null_mut(), 0)) });
    let stage = STAGES.get(report[0] as usize).unwrap_or(&"start");
    let errno = report
        .get(1..5)
        .map_or(0, |b| i32::from_ne_bytes(b.try_into().unwrap()));
    let error = io::Error::from_raw_os_error(errno);
    Err(io::Error::new(error.kind(), format!("{stage}: {error}")))
}

unsafe fn run_child(
    cmd: &Command,
    argv: &[*const libc::c_char],
    envp: &[*const libc::c_char],
    report: RawFd,
) -> ! {
    unsafe {
        let stage = match child_setup(cmd) {
            Ok(()) => {
                libc::execve(cmd.path.as_ptr(), argv.as_ptr(), envp.as_ptr());
                5
            }
            Err(stage) => stage,
        };
        let errno = (*libc::__errno_location()).to_ne_bytes();
        let message = [stage, errno[0], errno[1], errno[2], errno[3]];
        libc::write(report, message.as_ptr().cast(), message.len());
        libc::_exit(127)
    }
}

unsafe fn child_setup(cmd: &Command) -> Result<(), u8> {
    let step = |ok: bool, stage: u8| if ok { Ok(()) } else { Err(stage) };
    unsafe {
        // Received descriptors are always above 2, since the manager keeps its own stdio open.
        for (target, fd) in cmd.stdio.iter().enumerate() {
            step(libc::dup2(fd.as_raw_fd(), target as RawFd) >= 0, 0)?;
        }
        if let Some(channel) = cmd.channel {
            if channel.as_raw_fd() == CHANNEL_FD {
                step(libc::fcntl(CHANNEL_FD, libc::F_SETFD, 0) == 0, 0)?;
            } else {
                step(libc::dup2(channel.as_raw_fd(), CHANNEL_FD) >= 0, 0)?;
            }
        }

        // Own process group, so stopping the program also stops what it left behind.
        step(libc::setpgid(0, 0) == 0, 1)?;
        let mut empty = std::mem::zeroed();
        libc::sigemptyset(&mut empty);
        step(
            libc::sigprocmask(libc::SIG_SETMASK, &empty, ptr::null_mut()) == 0,
            1,
        )?;
        step(
            libc::signal(libc::SIGPIPE, libc::SIG_DFL) != libc::SIG_ERR,
            1,
        )?;

        for cap in 0..64 {
            let present = libc::prctl(libc::PR_CAPBSET_READ, cap, 0, 0, 0);
            if present == 1 && !cmd.capabilities.contains(cap) {
                step(libc::prctl(libc::PR_CAPBSET_DROP, cap, 0, 0, 0) == 0, 2)?;
            } else if present < 0 {
                break;
            }
        }

        step(libc::prctl(libc::PR_SET_KEEPCAPS, 1, 0, 0, 0) == 0, 3)?;
        step(
            libc::setgroups(cmd.groups.len() as _, cmd.groups.as_ptr()) == 0,
            3,
        )?;
        step(libc::setresgid(cmd.gid, cmd.gid, cmd.gid) == 0, 3)?;
        step(libc::setresuid(cmd.real_uid, cmd.uid, cmd.uid) == 0, 3)?;

        let bits = cmd.capabilities.bits();
        let half = |b: u64| CapData {
            effective: b as u32,
            permitted: b as u32,
            inheritable: b as u32,
        };
        let header = CapHeader {
            version: CAPABILITY_VERSION_3,
            pid: 0,
        };
        let data = [half(bits), half(bits >> 32)];
        step(
            libc::syscall(libc::SYS_capset, &header, data.as_ptr()) == 0,
            4,
        )?;
        for cap in (0..64).filter(|cap| cmd.capabilities.contains(*cap)) {
            step(
                libc::prctl(libc::PR_CAP_AMBIENT, libc::PR_CAP_AMBIENT_RAISE, cap, 0, 0) == 0,
                4,
            )?;
        }
        // Nothing below this process may gain privileges through setuid files or file capabilities.
        step(libc::prctl(libc::PR_SET_NO_NEW_PRIVS, 1, 0, 0, 0) == 0, 4)
    }
}
