// SPDX-License-Identifier: GPL-3.0-or-later
//! This process, from `kern.proc`.

use std::ffi::{CStr, c_char, c_int};
use std::io;

use nix::sys::resource::{UsageWho, getrusage};
use nix::unistd::{SysconfVar, sysconf};

use super::sysctl;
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
    // SAFETY: the value is an array of `kinfo_proc`, which has numbers, texts and pointers that nobody follows
    let records: Vec<libc::kinfo_proc> = unsafe { sysctl::structures(&value) }.collect();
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

/// # Safety
///
/// Nobody reads the environment meanwhile.
pub(crate) unsafe fn clear_environment() -> io::Result<()> {
    for (name, _) in std::env::vars_os() {
        // SAFETY: the caller vouches for it. A name of `vars_os` is not empty and has no `=` but as its first byte.
        unsafe { remove(&name) }?;
    }
    match std::env::vars_os().next() {
        None => Ok(()),
        Some(_) => Err(io::Error::other("a variable stays in the environment")),
    }
}

/// # Safety
///
/// Nobody reads the environment meanwhile.
unsafe fn remove(name: &std::ffi::OsStr) -> io::Result<()> {
    use std::os::unix::ffi::OsStrExt;
    let name = std::ffi::CString::new(name.as_bytes())?;
    // not `remove_var` of the standard library, which panics at a name that is refused
    // SAFETY: the caller vouches for it, and the name ends in zero.
    match unsafe { libc::unsetenv(name.as_ptr()) } {
        0 => Ok(()),
        _ => Err(io::Error::last_os_error()),
    }
}

/// Whether the program got rights from its file that its caller may not have: setuid or setgid.
pub fn has_rights_of_its_file() -> bool {
    // SAFETY: always safe to call.
    unsafe { libc::issetugid() != 0 }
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

fn program_name() -> &'static str {
    // SAFETY: the name is null or ends in zero. It is set before main(), and nothing here sets another.
    unsafe {
        let name = libc::getprogname();
        if name.is_null() {
            return "";
        }
        CStr::from_ptr(name).to_str().unwrap_or("")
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
        let part = |part: &[c_char]| -> Vec<u8> {
            let bytes = part.iter().map(|c| c.cast_unsigned());
            bytes.take_while(|c| *c != 0).collect()
        };
        let mut name = part(&thread.ki_tdname);
        name.extend(part(&thread.ki_moretdname));
        visit(Thread {
            id: thread.ki_tid.unsigned_abs(),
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

/// How many descriptors are open.
pub fn open_files() -> Option<u64> {
    // `libc` has no name for it. The kernel tells it of the calling process only, which is 0 here.
    const KERN_PROC_NFDS: c_int = 43;
    let numbers = [libc::CTL_KERN, libc::KERN_PROC, KERN_PROC_NFDS, 0];
    let value = sysctl::bytes_of(&numbers).ok()?;
    u64::try_from(c_int::from_ne_bytes(value.try_into().ok()?)).ok()
}

/// How readily the kernel ends this process when memory runs out: it has no such score.
pub fn oom_score() -> Option<i64> {
    None
}

pub fn set_oom_score(_score: i64) -> io::Result<()> {
    Err(io::ErrorKind::Unsupported.into())
}
