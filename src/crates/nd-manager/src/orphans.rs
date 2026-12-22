// SPDX-License-Identifier: GPL-3.0-or-later

//! Finds what programs left behind.
//!
//! A process can leave its session, and then outlives the kill of its program's process group. When its parent is gone
//! it becomes a child of the manager, because the manager is the subreaper of everything it starts.

use crate::sys::{check, prctl};
use std::collections::BTreeSet;
use std::fs;
use std::io;

pub fn adopt_orphans() -> io::Result<()> {
    check(prctl(libc::PR_SET_CHILD_SUBREAPER, 1, 0)).map(|_| ())
}

/// The children of this process, also those that exited and were not reaped.
///
/// The list can lack some if others exit while it is read. Each of those raises SIGCHLD, so the caller reads it again.
pub fn children() -> BTreeSet<libc::pid_t> {
    // A child belongs to the thread that made it or got it.
    let lists = fs::read_dir("/proc/self/task").and_then(|tasks| {
        tasks
            .map(
                |task| match fs::read_to_string(task?.path().join("children")) {
                    // The thread is gone, or the kernel does not have these files.
                    Err(e) if e.kind() == io::ErrorKind::NotFound && has_children_files() => {
                        Ok(String::new())
                    }
                    other => other,
                },
            )
            .collect::<io::Result<Vec<_>>>()
    });
    match lists {
        Ok(lists) => lists
            .iter()
            .flat_map(|list| list.split_ascii_whitespace())
            .filter_map(|pid| pid.parse().ok())
            .collect(),
        Err(_) => children_by_parent(),
    }
}

fn has_children_files() -> bool {
    fs::exists("/proc/thread-self/children").unwrap_or(false)
}

/// Slower, for kernels without CONFIG_PROC_CHILDREN.
fn children_by_parent() -> BTreeSet<libc::pid_t> {
    let own = std::process::id().to_string();
    fs::read_dir("/proc")
        .into_iter()
        .flatten()
        .filter_map(|entry| entry.ok()?.file_name().to_str()?.parse().ok())
        .filter(|pid| status(*pid).is_some_and(|s| field(&s, "PPid") == Some(&own)))
        .collect()
}

/// Whether a process has privileges that came from the policy.
///
/// The others are left alone: a mail program that alert notifications run may finish its delivery in the background,
/// and with a setuid file. Such files work only for programs with no_new_privs off, which gives the two away.
pub fn has_our_privileges(pid: libc::pid_t) -> bool {
    status(pid).is_some_and(|s| ours(&s))
}

fn ours(status: &str) -> bool {
    let is_root = field(status, "Uid").is_some_and(|ids| ids.split('\t').any(|id| id == "0"));
    let has_capabilities =
        field(status, "CapPrm").is_some_and(|set| set.bytes().any(|digit| digit != b'0'));
    let from_setuid_file = is_root && field(status, "NoNewPrivs") == Some("0");
    (is_root || has_capabilities) && !from_setuid_file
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
    fn privileges_from_setuid_files_are_not_ours() {
        let status = |uid: &str, caps: &str, no_new_privs: u8| {
            format!("Name:\tx\nUid:\t{uid}\nCapPrm:\t{caps}\nNoNewPrivs:\t{no_new_privs}\n")
        };
        let (none, some) = ("0000000000000000", "0000000000000004");
        for (ids, caps, no_new_privs, expected) in [
            ("7\t7\t7\t7", none, 1, false),
            ("7\t7\t7\t7", none, 0, false),
            ("7\t7\t7\t7", some, 1, true),
            ("7\t7\t7\t7", some, 0, true),
            ("0\t0\t0\t0", none, 1, true),
            ("7\t0\t0\t0", some, 1, true),
            ("7\t0\t0\t0", some, 0, false),
            ("0\t0\t0\t0", none, 0, false),
            ("70\t10\t100\t70", none, 1, false),
        ] {
            let status = status(ids, caps, no_new_privs);
            assert_eq!(ours(&status), expected, "{status}");
        }
    }
}
