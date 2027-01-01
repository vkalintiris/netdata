// SPDX-License-Identifier: GPL-3.0-or-later
//! This process, from `/proc/self`.

use std::ffi::CStr;
use std::path::Path;
use std::{fs, io};

use nix::sys::resource::{RLIM_INFINITY, Resource, getrlimit};
use nix::unistd::{SysconfVar, sysconf};

use crate::{ProcessMemory, Thread};

const THREADS: &str = "/proc/self/task";
const STATUS: &str = "/proc/self/status";
const OOM_SCORE: &str = "/proc/self/oom_score_adj";

/// `false` also when it cannot be known.
pub fn is_single_threaded() -> bool {
    fs::read_dir(THREADS).is_ok_and(|threads| threads.count() == 1)
}

/// # Safety
///
/// Nobody reads the environment meanwhile.
pub(crate) unsafe fn clear_environment() -> io::Result<()> {
    // SAFETY: the caller vouches for it.
    match unsafe { libc::clearenv() } {
        0 => Ok(()),
        _ => Err(io::Error::other("clearenv() failed")),
    }
}

/// Whether the program got rights from its file that its caller may not have: setuid, setgid or capabilities.
pub fn has_rights_of_its_file() -> bool {
    // SAFETY: always safe to call.
    unsafe { libc::getauxval(libc::AT_SECURE) != 0 }
}

/// The number that the system gives to the calling thread. Async-signal-safe.
pub fn thread_id() -> u64 {
    nix::unistd::gettid().as_raw().unsigned_abs().into()
}

/// For the tests: here the standard library has named the thread already.
#[cfg(test)]
pub(crate) fn name_for_test(_: &str) {}

/// The name of the calling thread, written to `buffer`. Async-signal-safe.
pub fn thread_name(buffer: &mut [u8; 32]) -> &str {
    // SAFETY: PR_GET_NAME writes at most 16 bytes, with the NUL. prctl() only makes a system call.
    unsafe { libc::prctl(libc::PR_GET_NAME, buffer.as_mut_ptr()) };
    CStr::from_bytes_until_nul(buffer)
        .ok()
        .and_then(|name| name.to_str().ok())
        .unwrap_or("")
}

/// Bytes of stack that a new thread gets when nobody says otherwise: the limit of the process, and 2 MiB without a limit, as
/// glibc has it on x86_64.
pub fn thread_stack_size() -> u64 {
    match getrlimit(Resource::RLIMIT_STACK) {
        Ok((soft, _)) if soft != RLIM_INFINITY => soft,
        _ => 2 << 20,
    }
}

/// Microseconds in a tick of the clock of `/proc`.
fn tick_us() -> u64 {
    let ticks = sysconf(SysconfVar::CLK_TCK).ok().flatten();
    let ticks = ticks.and_then(|ticks| u64::try_from(ticks).ok());
    1_000_000 / ticks.filter(|ticks| *ticks > 0).unwrap_or(100)
}

/// Shows each thread of this process to `visit`.
pub fn threads(visit: impl FnMut(Thread<'_>)) {
    threads_in(Path::new(THREADS), tick_us(), visit);
}

fn threads_in(root: &Path, tick_us: u64, mut visit: impl FnMut(Thread<'_>)) {
    for task in fs::read_dir(root).into_iter().flatten().flatten() {
        let Some(id) = task.file_name().to_str().and_then(|n| n.parse().ok()) else {
            continue;
        };
        let Ok(stat) = fs::read_to_string(task.path().join("stat")) else {
            continue;
        };
        if let Some((name, user, system)) = parse_stat(&stat) {
            visit(Thread {
                id,
                name,
                user: user.saturating_mul(tick_us),
                system: system.saturating_mul(tick_us),
            });
        }
    }
}

/// Name, user and system ticks of a `stat` file. The name may hold spaces and parentheses.
fn parse_stat(stat: &str) -> Option<(&str, u64, u64)> {
    let (head, tail) = stat.rsplit_once(')')?;
    let (_, name) = head.split_once('(')?;
    // the state is the first word here, and utime the twelfth
    let mut words = tail.split_whitespace().skip(11);
    let user = words.next()?.parse().ok()?;
    let system = words.next()?.parse().ok()?;
    Some((name, user, system))
}

pub fn memory_of_process() -> ProcessMemory {
    parse_status(&fs::read_to_string(STATUS).unwrap_or_default())
}

/// The names and numbers of a `status` file.
fn numbers(status: &str) -> impl Iterator<Item = (&str, u64)> {
    status.lines().filter_map(|line| {
        let (name, value) = line.split_once(':')?;
        Some((name, value.split_whitespace().next()?.parse().ok()?))
    })
}

fn parse_status(text: &str) -> ProcessMemory {
    let mut status = ProcessMemory::default();
    for (name, value) in numbers(text) {
        let bytes = Some(value.saturating_mul(1024));
        match name {
            "VmRSS" => status.resident = bytes,
            "RssAnon" => status.anonymous = bytes,
            "RssFile" => status.file = bytes,
            "RssShmem" => status.shared = bytes,
            "VmSwap" => status.swap = bytes,
            "Threads" => status.threads = Some(value),
            _ => {}
        }
    }
    status
}

/// The most bytes that this process ever had in memory, 0 when it is not known.
pub fn peak_memory() -> u64 {
    let status = fs::read_to_string(STATUS).unwrap_or_default();
    numbers(&status)
        .find(|(name, _)| *name == "VmHWM")
        .map_or(0, |(_, value)| value.saturating_mul(1024))
}

/// Bytes in memory that belong to no file: less work than [`memory_of_process`].
pub fn anonymous_memory() -> Option<usize> {
    let pages = fs::read_to_string("/proc/self/statm").ok()?;
    let mut pages = pages.split_whitespace().skip(1).map(str::parse::<usize>);
    let (resident, shared) = (pages.next()?.ok()?, pages.next()?.ok()?);
    let size = usize::try_from(sysconf(SysconfVar::PAGE_SIZE).ok()??).ok()?;
    Some(resident.saturating_sub(shared) * size)
}

/// The most files that a process can have open whatever its limits say: here the limits can be believed.
pub(crate) fn most_open_files() -> u64 {
    u64::MAX
}

/// How many descriptors are open.
pub fn open_files() -> Option<u64> {
    // the listing itself has one
    let listed = fs::read_dir("/proc/self/fd").ok()?.count() as u64;
    Some(listed.saturating_sub(1))
}

/// How readily the kernel ends this process when memory runs out: -1000 is never, 1000 is first. `None` where it does not say.
pub fn oom_score() -> Option<i64> {
    fs::read_to_string(OOM_SCORE).ok()?.trim().parse().ok()
}

pub fn set_oom_score(score: i64) -> io::Result<()> {
    fs::write(OOM_SCORE, score.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn threads_have_any_name() {
        let root = tempfile::tempdir().unwrap();
        for (id, name, user, system) in [(1, "netdata", 100, 50), (2, "a) (b", 10, 0)] {
            let task = root.path().join(id.to_string());
            fs::create_dir(&task).unwrap();
            let stat = format!("{id} ({name}) S 1 1 1 0 -1 0 0 0 0 0 {user} {system} 0 0 20 0\n");
            fs::write(task.join("stat"), stat).unwrap();
        }
        fs::create_dir(root.path().join("gone")).unwrap();
        fs::create_dir(root.path().join("3")).unwrap();
        let mut seen = Vec::new();
        threads_in(root.path(), 10_000, |t| {
            seen.push((t.id, t.name.to_owned(), t.user, t.system));
        });
        seen.sort();
        // the kernel names the threads, so nothing but the last parenthesis ends a name
        let expected = [
            (1, "netdata".to_owned(), 1_000_000, 500_000),
            (2, "a) (b".to_owned(), 100_000, 0),
        ];
        assert_eq!(seen, expected);
    }

    #[test]
    fn the_status_is_in_kib() {
        let text =
            "Name:\tnetdata\nVmHWM:\t 2000 kB\nVmRSS:\t  1000 kB\nRssAnon:\t 600 kB\nThreads:\t3\n";
        let expected = ProcessMemory {
            resident: Some(1000 * 1024),
            anonymous: Some(600 * 1024),
            threads: Some(3),
            ..ProcessMemory::default()
        };
        assert_eq!(parse_status(text), expected);
    }
}
