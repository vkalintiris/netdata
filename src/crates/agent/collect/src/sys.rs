// SPDX-License-Identifier: GPL-3.0-or-later
//! System calls that neither the standard library nor `nix` wraps. The `unsafe` code of the crate is here, and, for what
//! only eBPF needs, in `modules/cgroups/ebpf/sys.rs`.

use std::io;

use nix::unistd::{SysconfVar, sysconf};

/// Bytes of a page of memory.
pub(crate) fn page_size() -> u64 {
    sysconf(SysconfVar::PAGE_SIZE)
        .ok()
        .flatten()
        .and_then(|size| u64::try_from(size).ok())
        .unwrap_or(4096)
}

/// What `adjtimex` says about the clock.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct ClockState {
    pub synchronized: bool,
    /// The `STA_*` bits.
    pub status: i32,
    /// In microseconds, or nanoseconds with `STA_NANO`.
    pub offset: i64,
}

/// Reads the state of the clock, without changing it.
pub(crate) fn clock_state() -> io::Result<ClockState> {
    // SAFETY: `timex` is plain numbers, for which zero is valid
    let mut buffer: libc::timex = unsafe { std::mem::zeroed() };
    // SAFETY: the pointer is to a `timex` of ours; no mode bit is set, so the clock is only read
    let state = unsafe { libc::adjtimex(&raw mut buffer) };
    if state < 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(ClockState {
        synchronized: state != libc::TIME_ERROR,
        status: buffer.status,
        offset: buffer.offset,
    })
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
pub(crate) fn semaphores_used() -> io::Result<(u64, u64)> {
    let info = semaphore_control(libc::SEM_INFO)?;
    let count = |n: i32| u64::try_from(n).unwrap_or_default();
    Ok((count(info.semusz), count(info.semaem)))
}

/// The most arrays of semaphores, and the most semaphores.
pub(crate) fn semaphore_limits() -> io::Result<(u64, u64)> {
    let info = semaphore_control(IPC_INFO)?;
    let count = |n: i32| u64::try_from(n).unwrap_or_default();
    Ok((count(info.semmni), count(info.semmns)))
}

#[cfg(test)]
mod tests {
    #[test]
    fn a_page() {
        assert!(super::page_size().is_power_of_two());
    }
}
