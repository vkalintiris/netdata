// SPDX-License-Identifier: GPL-3.0-or-later
//! The only `unsafe` of this module: POSIX named semaphores and the id of the user, which `std` does not offer.

use std::{ffi::CStr, io, ptr::NonNull};

/// An open named semaphore.
pub(super) struct Semaphore(NonNull<libc::sem_t>);

// SAFETY: a semaphore is made to be used by several threads and processes; the pointer is its own until `drop`.
unsafe impl Send for Semaphore {}

impl Semaphore {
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

impl Drop for Semaphore {
    fn drop(&mut self) {
        // SAFETY: opened once, closed once.
        unsafe { libc::sem_close(self.0.as_ptr()) };
    }
}

/// The real user id of the process.
pub(super) fn user() -> u32 {
    // SAFETY: it has no arguments and cannot fail.
    unsafe { libc::getuid() }
}
