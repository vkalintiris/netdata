// SPDX-License-Identifier: GPL-3.0-or-later

//! Finds what programs left behind.
//!
//! A process can leave its session, and then outlives the kill of its program's process group. When its parent is gone
//! it becomes a child of the manager, because the manager is the subreaper of everything it starts.

use crate::service_lock::signal;
use crate::sys::{check, prctl};
use std::collections::BTreeSet;
use std::fs;
use std::io;
use std::os::unix::fs::MetadataExt;
use std::path::PathBuf;
use std::time::{Duration, Instant};

pub fn adopt_orphans() -> io::Result<()> {
    check(prctl(libc::PR_SET_CHILD_SUBREAPER, 1, 0)).map(|_| ())
}

/// The children of this process, also those that exited and were not reaped.
///
/// The list can lack some if others exit while it is read. Each of those raises SIGCHLD, so the caller reads it again.
pub fn children() -> BTreeSet<libc::pid_t> {
    // Only a process that starts and ends threads all the time needs more than a few.
    (0..100)
        .find_map(|_| children_of_threads().transpose())
        .and_then(Result::ok)
        .unwrap_or_else(children_by_parent)
}

/// A child belongs to the thread that made it or got it. Returns nothing if a thread ended meanwhile: its children have moved
/// to another one, and the kernel can leave out threads that come after it in the list. As it is in that list, but not in the
/// next, two equal ones are complete.
fn children_of_threads() -> io::Result<Option<BTreeSet<libc::pid_t>>> {
    let threads = threads()?;
    let mut children = BTreeSet::new();
    for thread in &threads {
        match fs::read_to_string(thread.join("children")) {
            Ok(list) => children.extend(list.split_ascii_whitespace().flat_map(str::parse::<i32>)),
            // The thread is gone, or the kernel does not have these files.
            Err(e) if e.kind() == io::ErrorKind::NotFound && has_children_files() => {
                return Ok(None);
            }
            Err(e) => return Err(e),
        }
    }
    Ok((threads == self::threads()?).then_some(children))
}

fn threads() -> io::Result<BTreeSet<PathBuf>> {
    let threads = fs::read_dir("/proc/self/task")?;
    threads.map(|thread| Ok(thread?.path())).collect()
}

fn has_children_files() -> bool {
    fs::exists("/proc/thread-self/children").unwrap_or(false)
}

/// Slower, for kernels without CONFIG_PROC_CHILDREN.
fn children_by_parent() -> BTreeSet<libc::pid_t> {
    let own = std::process::id().to_string();
    all_processes()
        .filter(|pid| status(*pid).is_some_and(|s| field(&s, "PPid") == Some(&own)))
        .collect()
}

pub fn all_processes() -> impl Iterator<Item = libc::pid_t> {
    let entries = fs::read_dir("/proc").into_iter().flatten();
    entries.filter_map(|entry| entry.ok()?.file_name().to_str()?.parse().ok())
}

/// Whether a process has privileges that came from the policy.
///
/// The others are left alone: a mail program that alert notifications run may finish its delivery in the background,
/// and with a setuid file or one with capabilities. Such files work only for programs with no_new_privs off, whose
/// bounding set is still `manager_limit`, that of the manager. The two together give them away, whatever user they are
/// now: the few programs that the manager starts like that keep their capabilities from what they execute.
///
/// What such a file started looks like ours if it then turned no_new_privs on or made its bounding set smaller, as
/// `setpriv` can. Nothing tells the two apart, and it is killed: a program of ours that nobody watches is worse.
pub fn has_our_privileges(pid: libc::pid_t, manager_limit: u64) -> bool {
    status(pid).is_some_and(|s| ours(&s, manager_limit))
}

/// Whether the real user of a process that still runs is this one.
pub fn runs_as(pid: libc::pid_t, uid: libc::uid_t) -> bool {
    status(pid).is_some_and(|s| {
        let real = field(&s, "Uid").and_then(|ids| ids.split('\t').next());
        real == Some(&uid.to_string()) && !has_ended(&s)
    })
}

/// Whether a process has ended and its parent does not know yet.
pub fn is_zombie(pid: u32) -> bool {
    status(pid as libc::pid_t).is_none_or(|s| has_ended(&s))
}

/// While other threads still write to a disk, a process has not ended, although its first thread has.
fn has_ended(status: &str) -> bool {
    let has_threads = || {
        let threads = field(status, "Threads").and_then(|count| count.parse().ok());
        threads.is_some_and(|count: u32| count > 1)
    };
    field(status, "State")
        .is_some_and(|s| s.starts_with('X') || s.starts_with('Z') && !has_threads())
}

/// Kills every process that runs as this user and has to do with this one: its children, and all that see the same files.
/// Others may only have a user with the same number, in a container. The root directory tells them apart, because the
/// service has a mount namespace of its own on many systems. Returns those that do not end within the time.
pub fn end_processes_of(uid: libc::uid_t, time: Duration) -> Vec<libc::pid_t> {
    let own = std::process::id().to_string();
    let namespace = |pid: &str| fs::read_link(format!("/proc/{pid}/ns/mnt")).ok();
    let root = |pid: &str| {
        let root = fs::metadata(format!("/proc/{pid}/root")).ok()?;
        Some((root.dev(), root.ino()))
    };
    let ours = (namespace("self"), root("self"));
    let sees_our_files = |pid: &str| {
        ours.0.is_some() && namespace(pid) == ours.0 || ours.1.is_some() && root(pid) == ours.1
    };
    let is_ours = |pid| {
        runs_as(pid, uid)
            && (status(pid).is_some_and(|s| field(&s, "PPid") == Some(&own))
                || sees_our_files(&pid.to_string()))
    };
    // Meanwhile a number can belong to a process of somebody else.
    let kill = |pid| signal(pid, libc::SIGKILL, || Ok(is_ours(pid)));
    end(
        || all_processes().filter(|pid| is_ours(*pid)).collect(),
        kill,
        time,
    )
}

/// The same for only the children of this process, wherever they are. It must not collect any meanwhile.
pub fn end_children_of(uid: libc::uid_t, time: Duration) -> Vec<libc::pid_t> {
    let find = || children().into_iter().filter(|pid| runs_as(*pid, uid));
    // SAFETY: kill() has no memory effects.
    let kill = |pid| check(unsafe { libc::kill(pid, libc::SIGKILL) });
    end(|| find().collect(), kill, time)
}

/// Each process makes its own children ours when it goes, so there may be others then.
///
/// One that forks and ends all the time is not found, however often this looks. The filter of `nd-fetch` keeps a downloader
/// from that.
fn end<T>(
    find: impl Fn() -> Vec<libc::pid_t>,
    kill: impl Fn(libc::pid_t) -> io::Result<T>,
    time: Duration,
) -> Vec<libc::pid_t> {
    let give_up_at = Instant::now() + time;
    loop {
        let left = find();
        if left.is_empty() || Instant::now() >= give_up_at {
            return left;
        }
        for pid in left {
            let _ = kill(pid);
        }
        std::thread::sleep(Duration::from_millis(5));
    }
}

fn ours(status: &str, manager_limit: u64) -> bool {
    let is_root = field(status, "Uid").is_some_and(|ids| ids.split('\t').any(|id| id == "0"));
    let has_capabilities =
        field(status, "CapPrm").is_some_and(|set| set.bytes().any(|digit| digit != b'0'));
    let limit = field(status, "CapBnd").and_then(|set| u64::from_str_radix(set, 16).ok());
    let from_a_file = field(status, "NoNewPrivs") == Some("0") && limit == Some(manager_limit);
    (is_root || has_capabilities) && !from_a_file
}

fn status(pid: libc::pid_t) -> Option<String> {
    fs::read_to_string(format!("/proc/{pid}/status")).ok()
}

fn field<'a>(status: &'a str, name: &str) -> Option<&'a str> {
    let mut lines = status.lines();
    lines.find_map(|line| line.strip_prefix(name)?.strip_prefix(':').map(str::trim))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn both_ways_find_the_same_children() {
        let mut child = std::process::Command::new("sleep")
            .arg("60")
            .spawn()
            .unwrap();
        let pid = child.id() as libc::pid_t;
        assert!(children().contains(&pid));
        assert!(children_by_parent().contains(&pid));
        child.kill().unwrap();
        child.wait().unwrap();
        assert!(!children().contains(&pid));
    }

    #[test]
    fn the_first_thread_is_not_the_process() {
        for (status, expected) in [
            ("State:\tS (sleeping)\nThreads:\t1\n", false),
            ("State:\tZ (zombie)\nThreads:\t1\n", true),
            ("State:\tZ (zombie)\n", true),
            ("State:\tX (dead)\nThreads:\t0\n", true),
            ("State:\tZ (zombie)\nThreads:\t2\n", false),
            ("State:\tZ (zombie)\nThreads:\t12\n", false),
        ] {
            assert_eq!(has_ended(status), expected, "{status}");
        }
    }

    #[test]
    fn privileges_from_files_are_not_ours() {
        let status = |uid: &str, caps: &str, no_new_privs: u8, limit: u64| {
            format!(
                "Name:\tx\nUid:\t{uid}\nCapPrm:\t{caps}\nCapBnd:\t{limit:016x}\nNoNewPrivs:\t{no_new_privs}\n"
            )
        };
        let (none, some) = ("0000000000000000", "0000000000000004");
        let (full, trimmed) = (0x1ff, 0x4);
        for (ids, caps, no_new_privs, limit, expected) in [
            ("7\t7\t7\t7", none, 1, trimmed, false),
            ("7\t7\t7\t7", none, 0, full, false),
            ("7\t7\t7\t7", some, 1, trimmed, true),
            // A file with capabilities, or a setuid program that became another user.
            ("7\t7\t7\t7", some, 0, full, false),
            ("7\t7\t7\t7", some, 0, trimmed, true),
            ("0\t0\t0\t0", none, 1, trimmed, true),
            ("7\t0\t0\t0", some, 1, trimmed, true),
            ("7\t0\t0\t0", some, 0, full, false),
            ("0\t0\t0\t0", none, 0, full, false),
            // From a 'setuid' entry, which runs without no_new_privs.
            ("7\t0\t0\t0", some, 0, trimmed, true),
            ("0\t0\t0\t0", some, 0, trimmed, true),
            ("70\t10\t100\t70", none, 1, trimmed, false),
        ] {
            let status = status(ids, caps, no_new_privs, limit);
            assert_eq!(ours(&status, full), expected, "{status}");
        }
    }
}
