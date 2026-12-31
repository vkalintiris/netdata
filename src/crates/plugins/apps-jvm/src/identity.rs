// SPDX-License-Identifier: GPL-3.0-or-later
//! What a Java process is part of, and the keys of its charts.
//!
//! A JVM that is the main process of a system service or of a Docker container keeps one history
//! over its restarts. Every other JVM has a history of its own, keyed by the process.

use crate::launch::LaunchName;
use crate::report::Process;
use crate::source::Owner;

/// A chart key: a letter for its kind (service, Docker, process) and a hash.
pub type Key = String;

/// The same ids from text as everywhere in Netdata, so that histories continue when the
/// collector is replaced.
fn hash(text: &str) -> String {
    nd_text::uuid::unparse_lower_compact(&nd_text::uuid::from_hash(text.as_bytes()))
}

pub fn process_key(boot_id: &str, owner: Owner) -> Key {
    let Owner {
        pid,
        start_ticks,
        uid,
    } = owner;
    format!("p{}", hash(&format!("{boot_id}:{pid}:{start_ticks}:{uid}")))
}

/// The labels of a JVM's charts. Empty means unknown.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Labels {
    pub jvm_name: String,
    pub service_name: String,
    pub container_name: String,
    pub image: String,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Role {
    /// The key of the service or container, if the process is in one.
    pub unit: Option<Key>,
    /// It is the main process of that unit, so it may claim the unit's key.
    pub primary: bool,
    pub labels: Labels,
    launch: Option<LaunchName>,
}

impl Role {
    pub fn claims(&self, key: &str) -> bool {
        self.primary && self.unit.as_deref() == Some(key)
    }

    /// The labels, with the application name only if the running version reads the command line
    /// the way it was read here.
    pub fn labels(&self, java_major: u32) -> Labels {
        let mut labels = self.labels.clone();
        if let Some(launch) = &self.launch {
            if launch.min_java <= java_major {
                labels.jvm_name = launch.name.clone();
            }
        }
        labels
    }
}

/// An unsafe or long label is left out as a whole, never cut.
fn label(text: &str, max: usize) -> String {
    let safe = |c: char| c.is_ascii_alphanumeric() || "-_.:@/+".contains(c);
    if text.len() <= max && text.chars().all(safe) {
        text.to_owned()
    } else {
        String::new()
    }
}

/// The unit of a system service. User managers and delegated subtrees can hold units with the
/// same name as a service of the host, so only the host's slices count.
fn system_leaf(cgroup: &str) -> Option<&str> {
    let mut name = cgroup.strip_prefix("/system.slice/")?;
    while let Some((slice, rest)) = name.split_once('/') {
        if slice.len() <= ".slice".len() || !slice.ends_with(".slice") {
            return None;
        }
        name = rest;
    }
    Some(name)
}

fn docker_id(cgroup: &str) -> Option<&str> {
    let systemd = system_leaf(cgroup)
        .and_then(|leaf| leaf.strip_prefix("docker-"))
        .and_then(|leaf| leaf.strip_suffix(".scope"));
    let id = systemd.or_else(|| cgroup.strip_prefix("/docker/"))?;
    let hex = id.len() == 64 && id.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'));
    hex.then_some(id)
}

/// How many PID namespaces a process is in, and its PID in the innermost.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
struct Namespace {
    depth: usize,
    inner_pid: u32,
}

impl From<&[u32]> for Namespace {
    fn from(pids: &[u32]) -> Namespace {
        Namespace {
            depth: pids.len(),
            inner_pid: pids.last().copied().unwrap_or(0),
        }
    }
}

pub fn role(process: &Process<'_>, launch: Option<LaunchName>) -> Role {
    let namespace = Namespace::from(process.namespace_pids);
    let parent_namespace = process
        .parent
        .map_or_else(Namespace::default, |p| p.namespace_pids.into());
    let mut role = Role::default();
    // a parent that started later is not the parent: the PID was reused
    let parent = process
        .parent
        .as_ref()
        .filter(|p| p.start_ticks <= process.start_ticks);
    if let Some(id) = docker_id(process.cgroup) {
        role.unit = Some(format!("d{}", hash(id)));
        // the first process of the container, or the one below Docker's own init
        role.primary = namespace.depth == 2
            && (namespace.inner_pid == 1
                || parent.is_some_and(|p| {
                    p.cgroup == process.cgroup
                        && p.command == "docker-init"
                        && parent_namespace
                            == Namespace {
                                depth: 2,
                                inner_pid: 1,
                            }
                }));
        if let Some(container) = &process.container {
            role.labels.container_name = label(container.name, 80);
            role.labels.image = label(container.image, 96);
        }
        return role;
    }
    match system_leaf(process.cgroup).filter(|l| l.len() > 8 && l.ends_with(".service")) {
        Some(leaf) => {
            role.unit = Some(format!("s{}", hash(leaf)));
            role.labels.service_name = label(leaf, 80);
            role.primary = namespace.depth == 1
                && parent_namespace.depth == 1
                && process.ppid == 1
                && parent.is_some_and(|p| p.pid == 1 && p.command == "systemd");
        }
        None => role.launch = launch,
    }
    role
}

#[cfg(test)]
mod tests;
