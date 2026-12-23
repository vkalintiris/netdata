// SPDX-License-Identifier: GPL-3.0-or-later

//! The lock of the service, and how commands reach the process that holds it. The user of the downloader has such a lock
//! too.
//!
//! It is one of the locks that belong to a process, because only of these the kernel tells the holder. They have a
//! trap: the lock is gone as soon as its process closes any descriptor of the file. So the service opens it once, and
//! never calls [`holder`] or [`wake`].

use crate::sys::{check, retry};
use std::fs::{File, OpenOptions};
use std::io;
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};
use std::os::unix::fs::OpenOptionsExt;
use std::path::Path;

/// Held until the process ends.
pub struct ServiceLock(#[allow(dead_code)] File);

impl ServiceLock {
    /// The signals of the manager must be blocked before, because commands may send SIGHUP from now on.
    pub fn take(path: &Path) -> Result<Self, String> {
        match try_lock(path) {
            Ok(Ok(file)) => Ok(Self(file)),
            Ok(Err(pid)) => Err(format!(
                "the service runs already, as process {pid}: stop it first"
            )),
            Err(e) => Err(format!("{}: {e}", path.display())),
        }
    }
}

/// Takes a lock that lasts as long as the file is open, or returns the process that has it.
pub fn try_lock(path: &Path) -> io::Result<Result<File, libc::pid_t>> {
    let file = open(path)?;
    match lock(&file, libc::F_SETLK) {
        Ok(_) => Ok(Ok(file)),
        Err(e) if matches!(e.raw_os_error(), Some(libc::EAGAIN | libc::EACCES)) => {
            Ok(Err(lock(&file, libc::F_GETLK)?.l_pid))
        }
        Err(e) => Err(e),
    }
}

/// Whoever can open the file can lock it and would then get the signals, so nobody but root may.
fn open(path: &Path) -> io::Result<File> {
    OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .mode(0o600)
        .custom_flags(libc::O_NOFOLLOW)
        .open(path)
}

fn lock(file: &File, command: libc::c_int) -> io::Result<libc::flock> {
    // SAFETY: flock is plain data, valid for reading and writing during the call.
    unsafe {
        let mut lock: libc::flock = std::mem::zeroed();
        lock.l_type = libc::F_WRLCK as _;
        lock.l_whence = libc::SEEK_SET as _;
        retry(|| check(libc::fcntl(file.as_raw_fd(), command, &mut lock)))?;
        Ok(lock)
    }
}

/// The process of the service, if it runs.
pub fn holder(path: &Path) -> io::Result<Option<libc::pid_t>> {
    let found = lock(&open(path)?, libc::F_GETLK)?;
    if found.l_type == libc::F_UNLCK as libc::c_short {
        return Ok(None);
    }
    if found.l_pid <= 0 {
        return Err(io::Error::other(
            "the service runs in another container: run the command there",
        ));
    }
    Ok(Some(found.l_pid))
}

/// Tells the service to look at the store again. Returns whether it runs.
pub fn wake(path: &Path) -> io::Result<bool> {
    while let Some(pid) = holder(path)? {
        if signal(pid, libc::SIGHUP, || {
            Ok(holder(path)?.is_some_and(|holder| holder == pid))
        })? {
            return Ok(true);
        }
    }
    Ok(false)
}

/// Sends a signal to a process that is not a child of this one, if it is still the same. `is_same` tells. Returns whether
/// the process got it.
pub fn signal(
    pid: libc::pid_t,
    signal: libc::c_int,
    is_same: impl Fn() -> io::Result<bool>,
) -> io::Result<bool> {
    // A pid could belong to another process by now, but this descriptor stays with the process it was opened for.
    // SAFETY: the calls take numbers, and the new descriptor is owned by nobody else.
    let process = check(unsafe { libc::syscall(libc::SYS_pidfd_open, pid, 0) } as libc::c_int)
        .map(|fd| unsafe { OwnedFd::from_raw_fd(fd) });
    if !is_same()? {
        return Ok(false);
    }
    let sent = match process {
        // SAFETY: no information is passed with the signal.
        Ok(process) => check(unsafe {
            let none = std::ptr::null::<libc::siginfo_t>();
            let fd = process.as_raw_fd();
            libc::syscall(libc::SYS_pidfd_send_signal, fd, signal, none, 0)
        } as libc::c_int),
        // Before Linux 5.3 there is only the number.
        // SAFETY: kill() has no memory effects.
        Err(_) => check(unsafe { libc::kill(pid, signal) }),
    };
    match sent {
        Err(e) if e.raw_os_error() == Some(libc::ESRCH) => Ok(false),
        other => other.map(|_| true),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::PermissionsExt;

    #[test]
    fn the_kernel_names_the_holder() {
        let path = std::env::temp_dir().join(format!("nd-lock-{}", std::process::id()));
        assert_eq!(holder(&path).unwrap(), None);
        assert!(!wake(&path).unwrap());
        // Whatever the umask of these tests is, others may not lock it.
        let mode = std::fs::metadata(&path).unwrap().permissions().mode();
        assert_eq!(mode & 0o7777, 0o600);

        // A process does not see its own locks.
        let (mut ready, mut tell) = std::io::pipe().unwrap();
        // SAFETY: the child only locks, writes and waits.
        let child = unsafe {
            let pid = libc::fork();
            if pid == 0 {
                // Under nohup it is ignored.
                libc::signal(libc::SIGHUP, libc::SIG_DFL);
                let file = open(&path);
                let locked = file.is_ok_and(|file| {
                    let locked = lock(&file, libc::F_SETLK).is_ok();
                    std::mem::forget(file);
                    locked
                });
                io::Write::write_all(&mut tell, &[locked as u8]).unwrap();
                libc::pause();
                libc::_exit(0);
            }
            pid
        };
        let mut byte = [0];
        io::Read::read_exact(&mut ready, &mut byte).unwrap();
        assert_eq!(byte, [1]);
        assert_eq!(holder(&path).unwrap(), Some(child));
        let refused = ServiceLock::take(&path).err().unwrap();
        assert!(refused.contains(&child.to_string()), "{refused}");
        assert!(wake(&path).unwrap());
        let mut status = 0;
        // SAFETY: status is valid for writing.
        assert_eq!(unsafe { libc::waitpid(child, &mut status, 0) }, child);
        assert_eq!(status, libc::SIGHUP);
        assert_eq!(holder(&path).unwrap(), None);
        std::fs::remove_file(path).unwrap();
    }
}
