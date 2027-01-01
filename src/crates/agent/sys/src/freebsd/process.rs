// SPDX-License-Identifier: GPL-3.0-or-later
//! This process, from `kern.proc`.

use std::ffi::{CStr, c_int};

use nix::sys::resource::{UsageWho, getrusage};
use nix::unistd::{SysconfVar, sysconf};

use super::sysctl;
use crate::unix::bsd::process::program_name;
use crate::{ProcessMemory, Thread};

/// Records of this process: one, or with `KERN_PROC_INC_THREAD` one for each thread.
fn records(more: c_int) -> impl Iterator<Item = libc::kinfo_proc> {
    let numbers = [
        libc::CTL_KERN,
        libc::KERN_PROC,
        libc::KERN_PROC_PID | more,
        nix::unistd::getpid().as_raw(),
    ];
    let value = sysctl::bytes_of(&numbers).unwrap_or_default();
    let records: Vec<libc::kinfo_proc> = sysctl::structures_in(&value).collect();
    let size = c_int::try_from(size_of::<libc::kinfo_proc>()).unwrap_or(0);
    // a kernel with another structure would give nonsense
    records.into_iter().filter(move |r| r.ki_structsize == size)
}

/// `false` also when it cannot be known.
pub fn is_single_threaded() -> bool {
    records(0)
        .next()
        .is_some_and(|process| process.ki_numthreads == 1)
}

/// The number that the system gives to the calling thread. Async-signal-safe.
pub fn thread_id() -> u64 {
    // SAFETY: always safe to call; it reads a field of the calling thread.
    let id = unsafe { libc::pthread_getthreadid_np() };
    id.unsigned_abs().into()
}

/// The name of the calling thread, written to `buffer`. Async-signal-safe.
pub fn thread_name(buffer: &mut [u8; 32]) -> &str {
    // SAFETY: it writes at most the size of the buffer, with the NUL. For the calling thread it takes no lock.
    unsafe {
        libc::pthread_get_name_np(
            libc::pthread_self(),
            buffer.as_mut_ptr().cast(),
            buffer.len(),
        );
    }
    let name = CStr::from_bytes_until_nul(buffer).ok();
    let name = name.and_then(|name| name.to_str().ok()).unwrap_or("");
    // the first thread has the name of the program, which this call does not tell
    if name.is_empty() {
        program_name()
    } else {
        name
    }
}

/// Bytes of stack that a new thread gets when nobody says otherwise. The limit of the process is for its first thread only.
pub fn thread_stack_size() -> u64 {
    2 << 20
}

/// Shows each thread of this process to `visit`.
pub fn threads(mut visit: impl FnMut(Thread<'_>)) {
    let microseconds = |time: libc::timeval| {
        let seconds = u64::try_from(time.tv_sec).unwrap_or(0);
        seconds.saturating_mul(1_000_000) + u64::try_from(time.tv_usec).unwrap_or(0)
    };
    for thread in records(libc::KERN_PROC_INC_THREAD) {
        // the kernel has a name in two parts, for programs that know only the first
        let mut name = sysctl::text_in(&thread.ki_tdname);
        name.extend(sysctl::text_in(&thread.ki_moretdname));
        visit(Thread {
            id: thread.ki_tid.unsigned_abs().into(),
            name: std::str::from_utf8(&name).unwrap_or(""),
            user: microseconds(thread.ki_rusage.ru_utime),
            system: microseconds(thread.ki_rusage.ru_stime),
        });
    }
}

/// The kernel does not tell the kinds of memory apart, but for a walk over all that is mapped.
pub fn memory_of_process() -> ProcessMemory {
    let page = sysconf(SysconfVar::PAGE_SIZE).ok().flatten();
    let page = page.and_then(|page| u64::try_from(page).ok());
    records(0)
        .next()
        .map_or_else(ProcessMemory::default, |process| {
            let pages = u64::try_from(process.ki_rssize).ok();
            ProcessMemory {
                resident: pages.zip(page).map(|(pages, page)| pages * page),
                threads: u64::try_from(process.ki_numthreads).ok(),
                ..ProcessMemory::default()
            }
        })
}

/// The most bytes that this process ever had in memory, 0 when it is not known.
pub fn peak_memory() -> u64 {
    let usage = getrusage(UsageWho::RUSAGE_SELF);
    usage
        .ok()
        .and_then(|usage| u64::try_from(usage.max_rss()).ok())
        .map_or(0, |kib| kib.saturating_mul(1024))
}

/// Bytes in memory that belong to no file: not known, see [`memory_of_process`].
pub fn anonymous_memory() -> Option<usize> {
    None
}

/// The most files that a process can have open whatever its limits say: here the limits can be believed.
pub(crate) fn most_open_files() -> u64 {
    u64::MAX
}

/// How many descriptors are open.
pub fn open_files() -> Option<u64> {
    // `libc` has no name for it. The kernel tells it of the calling process only, which is 0 here.
    const KERN_PROC_NFDS: c_int = 43;
    let numbers = [libc::CTL_KERN, libc::KERN_PROC, KERN_PROC_NFDS, 0];
    let value = sysctl::bytes_of(&numbers).ok()?;
    u64::try_from(c_int::from_ne_bytes(value.try_into().ok()?)).ok()
}
