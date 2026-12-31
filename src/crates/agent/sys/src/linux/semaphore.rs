// SPDX-License-Identifier: GPL-3.0-or-later
//! The figures of the System V semaphores.

use std::io;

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
