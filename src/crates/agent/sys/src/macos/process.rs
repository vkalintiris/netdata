// SPDX-License-Identifier: GPL-3.0-or-later
//! This process and its threads, from Mach and `proc_pidinfo()`.

use std::ffi::CStr;
use std::mem::MaybeUninit;

use nix::sys::resource::{UsageWho, getrusage};

use super::{mach, proc, sysctl};
use crate::unix::bsd::process::program_name;
use crate::{ProcessMemory, Thread};

fn count_of_threads() -> Option<u64> {
    let info: libc::proc_taskinfo = proc::info(proc::this(), libc::PROC_PIDTASKINFO, 0).ok()?;
    u64::try_from(info.pti_threadnum).ok()
}

/// `false` also when it cannot be known.
pub fn is_single_threaded() -> bool {
    count_of_threads() == Some(1)
}

/// The number that the system gives to the calling thread. Async-signal-safe.
pub fn thread_id() -> u64 {
    let mut id = 0;
    // SAFETY: for the calling thread it reads a field of it, and there is a place for the number.
    unsafe { libc::pthread_threadid_np(libc::pthread_self(), &raw mut id) };
    id
}

/// The name of the calling thread, written to `buffer`. Async-signal-safe.
pub fn thread_name(buffer: &mut [u8; 32]) -> &str {
    // SAFETY: it writes at most the size of the buffer, with the NUL. For the calling thread it takes no lock.
    unsafe {
        libc::pthread_getname_np(
            libc::pthread_self(),
            buffer.as_mut_ptr().cast(),
            buffer.len(),
        );
    }
    let name = CStr::from_bytes_until_nul(buffer).ok();
    match name.and_then(|name| name.to_str().ok()) {
        None | Some("") => program_name(),
        Some(name) => name,
    }
}

/// The time that the calling thread used, as [`crate::processor_time`].
pub fn thread_processor_time() -> Option<(u64, u64)> {
    mach::time_of_this_thread()
}

/// Bytes of stack that a thread of a C library gets when nobody says otherwise. Those of Rust get 2 MiB.
pub fn thread_stack_size() -> u64 {
    let mut attributes = MaybeUninit::<libc::pthread_attr_t>::uninit();
    let mut size = 0;
    // SAFETY: the attributes are initialized before they are read, and only then; they are destroyed once.
    unsafe {
        if libc::pthread_attr_init(attributes.as_mut_ptr()) == 0 {
            libc::pthread_attr_getstacksize(attributes.as_ptr(), &raw mut size);
            libc::pthread_attr_destroy(attributes.as_mut_ptr());
        }
    }
    size as u64
}

/// Shows each thread of this process to `visit`.
pub fn threads(mut visit: impl FnMut(Thread<'_>)) {
    let Some(threads) = mach::Threads::list() else {
        return;
    };
    for (id, thread) in threads.iter() {
        let name = sysctl::text_in(&thread.pth_name);
        let name = std::str::from_utf8(&name).unwrap_or("");
        visit(Thread {
            id,
            // as [`thread_name`]
            name: if name.is_empty() {
                program_name()
            } else {
                name
            },
            user: thread.pth_user_time / 1000,
            system: thread.pth_system_time / 1000,
        });
    }
}

/// What of it is shared, the kernel does not tell.
pub fn memory_of_process() -> ProcessMemory {
    let memory = mach::task_vm_info();
    ProcessMemory {
        resident: memory.map(|m| m.resident_size),
        anonymous: memory.map(|m| m.internal),
        file: memory.map(|m| m.external),
        shared: None,
        // compressed pages are what other systems would have written to the disk
        swap: memory.map(|m| m.compressed),
        threads: count_of_threads(),
    }
}

/// The most bytes that this process ever had in memory, 0 when it is not known.
pub fn peak_memory() -> u64 {
    let usage = getrusage(UsageWho::RUSAGE_SELF);
    // bytes, where other systems have KiB
    usage.map_or(0, |usage| u64::try_from(usage.max_rss()).unwrap_or(0))
}

/// Bytes in memory that belong to no file.
pub fn anonymous_memory() -> Option<usize> {
    usize::try_from(mach::task_vm_info()?.internal).ok()
}

/// How many descriptors are open.
pub fn open_files() -> Option<u64> {
    let open: Vec<libc::proc_fdinfo> = proc::list(proc::this(), libc::PROC_PIDLISTFDS, 0).ok()?;
    Some(open.len() as u64)
}

/// The most files that a process can have open. The kernel accepts a higher limit, or none, and does not keep it.
pub(crate) fn most_open_files() -> u64 {
    sysctl::number(c"kern.maxfilesperproc").unwrap_or(u64::MAX)
}

/// The parent of a process, and whether it is a zombie that nobody has reaped. `None` when there is no such process, and for
/// a process of another user unless this one is root's.
pub fn parent_and_is_zombie(pid: i32) -> Option<(u32, bool)> {
    // with 1 as argument zombies are found too
    let found: libc::proc_bsdinfo = proc::info(pid, libc::PROC_PIDTBSDINFO, 1).ok()?;
    Some((found.pbi_ppid, found.pbi_status == libc::SZOMB))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_thread_is_told_of_as_it_knows_itself() {
        let worker = std::thread::Builder::new().name("worker".into());
        let worker = worker.spawn(|| {
            let start = std::time::Instant::now();
            while start.elapsed().as_millis() < 50 {
                std::hint::black_box(0);
            }
            let (user, _) = thread_processor_time().unwrap();
            let mut seen = None;
            threads(|thread| {
                if thread.id == thread_id() {
                    seen = Some((thread.name.to_owned(), thread.user));
                }
            });
            (user, seen.unwrap())
        });
        let (before, (name, user)) = worker.unwrap().join().unwrap();
        assert_eq!(name, "worker");
        // microseconds, whatever other programs take of the 50 ms
        assert!((1_000..=60_000).contains(&before), "{before}");
        assert!((before..before + 10_000).contains(&user), "{before} {user}");
    }

    #[test]
    fn memory_is_near_what_ps_reads() {
        crate::macos::alone(
            "macos::process::tests::memory_is_near_what_ps_reads",
            || {
                let ps: libc::proc_taskinfo =
                    proc::info(proc::this(), libc::PROC_PIDTASKINFO, 0).unwrap();
                let memory = memory_of_process();
                let resident = memory.resident.unwrap();
                assert!(resident.abs_diff(ps.pti_resident_size) < 1 << 20);
                assert!(
                    memory
                        .anonymous
                        .is_some_and(|bytes| bytes > 0 && bytes <= resident)
                );
                assert!(peak_memory() >= resident / 2);
            },
        );
    }

    #[test]
    fn a_limit_is_no_higher_than_what_can_be_opened() {
        let (soft, hard) = crate::open_files_limits().unwrap();
        assert!(soft <= most_open_files() && hard <= most_open_files());
        assert!(most_open_files() < 1 << 30);
        assert!(thread_stack_size() >= 16 << 10);
    }
}
