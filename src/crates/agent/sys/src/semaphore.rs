// SPDX-License-Identifier: GPL-3.0-or-later
//! POSIX named semaphores, and the figures of the System V ones.

use std::{ffi::CStr, io, ptr::NonNull};

/// An open named semaphore.
pub struct NamedSemaphore(NonNull<libc::sem_t>);

// SAFETY: a semaphore is made to be used by several threads and processes; the pointer is its own until `drop`.
unsafe impl Send for NamedSemaphore {}

impl NamedSemaphore {
    /// One that exists; none is made.
    pub fn open(name: &CStr) -> io::Result<Self> {
        // SAFETY: `name` ends in zero; without O_CREAT `sem_open` takes no more arguments.
        let sem = unsafe { libc::sem_open(name.as_ptr(), 0) };
        match NonNull::new(sem) {
            Some(sem) if sem.as_ptr() != libc::SEM_FAILED => Ok(Self(sem)),
            _ => Err(io::Error::last_os_error()),
        }
    }

    /// Takes it if it is free now.
    pub fn try_wait(&self) -> io::Result<bool> {
        // SAFETY: the pointer is that of an open semaphore.
        if unsafe { libc::sem_trywait(self.0.as_ptr()) } == 0 {
            return Ok(true);
        }
        match io::Error::last_os_error() {
            error if error.kind() == io::ErrorKind::WouldBlock => Ok(false),
            error if error.kind() == io::ErrorKind::Interrupted => Ok(false),
            error => Err(error),
        }
    }

    /// Gives it back. Only for who has taken it.
    pub fn post(&self) {
        // SAFETY: the pointer is that of an open semaphore.
        unsafe { libc::sem_post(self.0.as_ptr()) };
    }
}

impl Drop for NamedSemaphore {
    fn drop(&mut self) {
        // SAFETY: opened once, closed once.
        unsafe { libc::sem_close(self.0.as_ptr()) };
    }
}

const IPC_INFO: libc::c_int = 3;

/// `struct seminfo` of the kernel; `libc` has it for glibc only.
#[repr(C)]
#[derive(Default)]
struct SemaphoreInfo {
    semmap: libc::c_int,
    semmni: libc::c_int,
    semmns: libc::c_int,
    semmnu: libc::c_int,
    semmsl: libc::c_int,
    semopm: libc::c_int,
    semume: libc::c_int,
    semusz: libc::c_int,
    semvmx: libc::c_int,
    semaem: libc::c_int,
}

fn semaphore_control(command: libc::c_int) -> io::Result<SemaphoreInfo> {
    let mut info = SemaphoreInfo::default();
    // SAFETY: with `SEM_INFO` and `IPC_INFO` the fourth argument is a pointer to a `seminfo`, which the kernel fills
    let result = unsafe { libc::semctl(0, 0, command, &raw mut info) };
    if result < 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(info)
}

/// The arrays of semaphores that exist, and the semaphores in them.
pub fn semaphores_used() -> io::Result<(u64, u64)> {
    let info = semaphore_control(libc::SEM_INFO)?;
    let count = |n: i32| u64::try_from(n).unwrap_or_default();
    Ok((count(info.semusz), count(info.semaem)))
}

/// The most arrays of semaphores, and the most semaphores.
pub fn semaphore_limits() -> io::Result<(u64, u64)> {
    let info = semaphore_control(IPC_INFO)?;
    let count = |n: i32| u64::try_from(n).unwrap_or_default();
    Ok((count(info.semmni), count(info.semmns)))
}
