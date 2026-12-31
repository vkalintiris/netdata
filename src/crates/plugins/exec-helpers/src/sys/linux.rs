// SPDX-License-Identifier: GPL-3.0-or-later
//! System calls that only Linux has, or that only the supervision there uses.

use std::io;
use std::os::fd::{AsRawFd, BorrowedFd, RawFd};
use std::os::unix::process::ExitStatusExt;
use std::process::ExitStatus;

use nix::errno::Errno;
use nix::unistd::Pid;

/// Closes `first` and all descriptors above it. Only right before the command is executed, or when all of them came from
/// the caller: what this program still uses must not be among them.
pub fn close_from(first: RawFd) -> io::Result<()> {
    close_from_except(first, &[])
}

/// As [`close_from`], but leaves the descriptors in `kept` open.
pub fn close_from_except(first: RawFd, kept: &[BorrowedFd<'_>]) -> io::Result<()> {
    let mut kept: Vec<RawFd> = kept.iter().map(AsRawFd::as_raw_fd).collect();
    kept.sort_unstable();
    let mut start = first;
    for fd in kept.iter().copied().filter(|fd| *fd >= first) {
        if start < fd {
            close_between(start, fd - 1)?;
        }
        start = fd + 1;
    }
    close_between(start, RawFd::MAX)
}

/// Closes the descriptors from `first` to `last`, for the two functions above and under their rule.
fn close_between(first: RawFd, last: RawFd) -> io::Result<()> {
    let start = u32::try_from(first).map_err(|_| Errno::EINVAL)?;
    let end = u32::try_from(last).map_err(|_| Errno::EINVAL)?;
    // SAFETY: the call takes three integers. What it closes nobody owns, by the rule above.
    if unsafe { libc::syscall(libc::SYS_close_range, start, end, 0u32) } == 0 {
        return Ok(());
    }
    // Before Linux 5.9, and where a filter of system calls does not know this one.
    let mut open = Vec::new();
    for entry in std::fs::read_dir("/proc/self/fd")? {
        if let Some(fd) = entry?
            .file_name()
            .to_str()
            .and_then(|name| name.parse().ok())
        {
            open.push(fd);
        }
    }
    for fd in open.into_iter().filter(|fd| (first..=last).contains(fd)) {
        // SAFETY: as above. The descriptor of the listing itself is closed already, which gives a harmless EBADF.
        unsafe { libc::close(fd) };
    }
    Ok(())
}

/// Gives all signals their usual effect.
pub fn reset_dispositions() {
    const LAST: i32 = 64;
    /// What the call wants to hear: the size of the mask in the kernel, one bit for each signal.
    const SIZE_OF_MASK: usize = if cfg!(any(target_arch = "mips", target_arch = "mips64")) {
        16
    } else {
        8
    };
    // The structure of the kernel differs between processors, but has at most eight words everywhere, and all zero
    // means the same: SIG_DFL, no flags, an empty mask.
    let usual = [0u64; 8];
    for signal in 1..=LAST {
        // Not by the function of the C library, which refuses the signals that it keeps for itself. The kernel refuses
        // SIGKILL and SIGSTOP, which always have their usual effect.
        // SAFETY: the kernel only reads from `usual`, and less than it has. No handler is installed.
        unsafe {
            libc::syscall(
                libc::SYS_rt_sigaction,
                signal,
                usual.as_ptr(),
                std::ptr::null_mut::<u64>(),
                SIZE_OF_MASK,
            )
        };
    }
}

/// Gives up all capabilities, and with the inheritable ones the ambient ones, and checks that none is left.
pub fn drop_capabilities() -> io::Result<()> {
    /// `struct __user_cap_header_struct` of `linux/capability.h`.
    #[repr(C)]
    struct Header {
        version: u32,
        pid: i32,
    }
    /// `struct __user_cap_data_struct`: this version of the call takes two, for 64 capabilities.
    #[repr(C)]
    #[derive(Clone, Copy, PartialEq)]
    struct Data {
        effective: u32,
        permitted: u32,
        inheritable: u32,
    }
    const VERSION_3: u32 = 0x2008_0522;
    const NONE: [Data; 2] = [Data {
        effective: 0,
        permitted: 0,
        inheritable: 0,
    }; 2];

    let mut header = Header {
        version: VERSION_3,
        pid: 0,
    };
    // SAFETY: both structures have the layout of the kernel and live through the call.
    if unsafe { libc::syscall(libc::SYS_capset, &raw mut header, NONE.as_ptr()) } != 0 {
        return Err(io::Error::last_os_error());
    }
    let mut left = NONE;
    // SAFETY: as above, and the kernel writes at most the two elements that `left` has.
    if unsafe { libc::syscall(libc::SYS_capget, &raw mut header, left.as_mut_ptr()) } != 0 {
        return Err(io::Error::last_os_error());
    }
    if left != NONE {
        return Err(io::Error::other("capabilities are left"));
    }
    Ok(())
}

/// Whether the file gives capabilities to who runs it.
pub fn has_file_capabilities(file: BorrowedFd<'_>) -> nix::Result<bool> {
    // SAFETY: the name is a C string, and with a size of 0 the kernel writes nothing to the buffer.
    let size = unsafe {
        libc::fgetxattr(
            file.as_raw_fd(),
            c"security.capability".as_ptr(),
            std::ptr::null_mut(),
            0,
        )
    };
    match Errno::result(size) {
        Ok(_) => Ok(true),
        Err(Errno::ENODATA | Errno::ENOTSUP) => Ok(false),
        Err(error) => Err(error),
    }
}

/// Whether a child has ended. It is not reaped, so its number still belongs to it and to its process group.
pub fn has_ended(child: Pid) -> nix::Result<bool> {
    let id = libc::id_t::try_from(child.as_raw()).map_err(|_| Errno::ECHILD)?;
    // SAFETY: all zero is a valid value of this structure of integers.
    let mut info: libc::siginfo_t = unsafe { std::mem::zeroed() };
    let options = libc::WEXITED | libc::WNOHANG | libc::WNOWAIT;
    // SAFETY: `info` is a valid place for the one structure that the kernel writes.
    Errno::result(unsafe { libc::waitid(libc::P_PID, id, &mut info, options) })?;
    // SAFETY: waitid() fills the fields of a child, and leaves the zeros when none has ended.
    Ok(unsafe { info.si_pid() } == child.as_raw())
}

/// Reaps one child that has ended; `None` when all of them still run. ECHILD says that there is no child.
///
/// `nix::sys::wait` cannot give the status of a child that was killed by a real time signal.
pub fn reap_one() -> nix::Result<Option<(Pid, ExitStatus)>> {
    let mut status = 0;
    // __WALL: also children made by clone() that announce their end by another signal than SIGCHLD.
    // SAFETY: `status` is a valid place for the one integer that waitpid() writes.
    let pid = unsafe { libc::waitpid(-1, &mut status, libc::WNOHANG | libc::__WALL) };
    Ok(match Errno::result(pid)? {
        0 => None,
        pid => Some((Pid::from_raw(pid), ExitStatus::from_raw(status))),
    })
}
