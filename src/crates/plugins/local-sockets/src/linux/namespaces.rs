// SPDX-License-Identifier: GPL-3.0-or-later
//! The network namespaces of containers.
//!
//! Netlink answers for the namespace that a thread was in when it opened its socket. So threads that live only for this
//! enter one namespace after the other. That changes nothing for the rest of the program: on Linux a network namespace
//! belongs to a thread, not to a process, and these threads never come back. No helper process is needed.
//!
//! To enter takes `CAP_SYS_ADMIN`. Without it, the files in `/proc/<pid>/net` show the namespace of any process that we may
//! look at, with less detail.

use std::collections::HashMap;
use std::fs::File;
use std::io;
use std::os::unix::fs::MetadataExt;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::thread;

use nix::sched::{CloneFlags, setns};

use super::proc_fs::ProcFs;
use super::tables::Request;
use crate::{Entry, Report};

/// The kernel walks through the table of the whole host for each namespace, so more threads would be felt by others.
const MAX_THREADS: usize = 4;
/// If this many processes of a container ended since we saw them, the container is ending too.
const MAX_CANDIDATES: usize = 8;

struct Namespace {
    inode: u64,
    /// Some of the processes in it.
    pids: Vec<u32>,
}

/// The namespace of this process.
pub fn own() -> io::Result<u64> {
    Ok(std::fs::metadata("/proc/self/ns/net")?.ino())
}

pub fn read_others(proc: &ProcFs, request: &Request, own: u64, report: &mut Report) -> Vec<Entry> {
    let pids = proc.pids().unwrap_or_else(|error| {
        report.warn(format!("cannot list processes: {error}"));
        Vec::new()
    });
    let namespaces = find(proc, &pids, own);
    report.namespaces += namespaces.len();

    let next = AtomicUsize::new(0);
    let work = || {
        let mut result = Outcome::default();
        while let Some(namespace) = namespaces.get(next.fetch_add(1, Ordering::Relaxed)) {
            result.read(proc, request, namespace);
        }
        result
    };
    let mut entries = Vec::new();
    thread::scope(|scope| {
        let threads: Vec<_> = (0..namespaces.len().min(MAX_THREADS))
            .map(|_| {
                thread::Builder::new()
                    .name("namespaces".to_owned())
                    .spawn_scoped(scope, work)
            })
            .collect();
        for thread in threads {
            match thread.map(|thread| thread.join()) {
                Ok(Ok(result)) => {
                    entries.extend(result.entries);
                    report.namespaces_failed += result.failed;
                    result.warnings.into_iter().for_each(|w| report.warn(w));
                }
                Ok(Err(_)) => report.warn("a thread for namespaces crashed".to_owned()),
                Err(error) => report.warn(format!("cannot start a thread: {error}")),
            }
        }
    });
    entries
}

fn find(proc: &ProcFs, pids: &[u32], own: u64) -> Vec<Namespace> {
    let mut found: HashMap<u64, Vec<u32>> = HashMap::new();
    for pid in pids {
        if let Some(inode) = proc.link_inode(&format!("{pid}/ns/net"), "net")
            && inode != own
        {
            let pids = found.entry(inode).or_default();
            if pids.len() < MAX_CANDIDATES {
                pids.push(*pid);
            }
        }
    }
    found
        .into_iter()
        .map(|(inode, pids)| Namespace { inode, pids })
        .collect()
}

/// What one thread found.
#[derive(Default)]
struct Outcome {
    entries: Vec<Entry>,
    failed: usize,
    warnings: Vec<String>,
}

impl Outcome {
    fn read(&mut self, proc: &ProcFs, request: &Request, namespace: &Namespace) {
        let Some((pid, file)) = open(proc, namespace) else {
            self.failed += 1;
            self.warnings.push(format!(
                "no process is left in network namespace {}",
                namespace.inode
            ));
            return;
        };
        let pid = pid.to_string();
        let mut warn = |warning| self.warnings.push(warning);
        let entries = match setns(&file, CloneFlags::CLONE_NEWNET) {
            Ok(()) => request.read(proc, &pid, namespace.inode, &mut warn),
            Err(_) => request.read_files(proc, &pid, namespace.inode, &mut warn),
        };
        self.entries.extend(entries);
    }
}

/// Opens the namespace through one of its processes. While it is open the namespace stays, also without processes.
fn open(proc: &ProcFs, namespace: &Namespace) -> Option<(u32, File)> {
    namespace.pids.iter().find_map(|pid| {
        let file = proc.open_file(&format!("{pid}/ns/net")).ok()?;
        // the process may have moved, or the PID may be of another one by now
        (file.metadata().ok()?.ino() == namespace.inode).then_some((*pid, file))
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::symlink;

    #[test]
    fn finds_each_namespace_once() {
        let directory = tempfile::tempdir().unwrap();
        for (pid, link) in [
            ("1", "net:[100]"),
            ("20", "net:[200]"),
            ("21", "net:[200]"),
            ("30", "net:[300]"),
            ("40", "mnt:[400]"),
            ("self", "net:[500]"),
        ] {
            let ns = directory.path().join(pid).join("ns");
            std::fs::create_dir_all(&ns).unwrap();
            symlink(link, ns.join("net")).unwrap();
        }
        // a process that we may not look at
        std::fs::create_dir(directory.path().join("50")).unwrap();

        let proc = ProcFs::fixture(directory.path());
        let pids = proc.pids().unwrap();
        assert_eq!(pids, [1, 20, 21, 30, 40, 50]);
        let mut found = find(&proc, &pids, 100);
        found.sort_by_key(|namespace| namespace.inode);
        let found: Vec<_> = found
            .iter()
            .map(|namespace| (namespace.inode, namespace.pids.as_slice()))
            .collect();
        assert_eq!(found, [(200, [20, 21].as_slice()), (300, &[30])]);
    }

    #[test]
    fn a_process_that_moved_away_is_passed_over() {
        let directory = tempfile::tempdir().unwrap();
        for pid in ["1", "2", "3"] {
            std::fs::create_dir_all(directory.path().join(pid).join("ns")).unwrap();
        }
        for pid in ["2", "3"] {
            std::fs::write(directory.path().join(pid).join("ns/net"), "").unwrap();
        }
        let wanted = directory.path().join("3/ns/net").metadata().unwrap().ino();
        let proc = ProcFs::fixture(directory.path());
        let mut namespace = Namespace {
            inode: wanted,
            pids: vec![1, 2, 3],
        };
        assert_eq!(open(&proc, &namespace).unwrap().0, 3);
        namespace.pids.pop();
        assert!(open(&proc, &namespace).is_none());
    }
}
