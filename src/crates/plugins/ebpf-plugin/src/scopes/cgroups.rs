// SPDX-License-Identifier: GPL-3.0-or-later
//! The cgroups and services that the daemon draws charts for, and the processes in them. The daemon tells them over `netipc`; a module of its
//! own asks, on a thread of its own, so that no other waits for the answer.

use std::{
    fs,
    path::{Path, PathBuf},
    sync::{Arc, Mutex, PoisonError},
};

use nd_plugin::{Cx, Env, Failure, Module, ModuleDef, Start};
use netipc::{
    protocol::{PROFILE_BASELINE, PROFILE_SHM_FUTEX, PROFILE_SHM_HYBRID},
    service::cgroups_snapshot::{CgroupsClient, ClientConfig},
};
use rustc_hash::FxHashMap;

use crate::Shared;

const SERVICE: &str = "cgroups-snapshot";
const TIMEOUT_MS: u32 = 5000;
/// Seconds between two questions.
const EVERY: u32 = 30;
/// In the options of a cgroup: it is a service of systemd.
const IS_SERVICE: u32 = 1 << 1;

pub const MODULE: ModuleDef<Shared> = ModuleDef {
    thread: "CGROUPS",
    ..ModuleDef::new("ebpf.plugin", "cgroups", Start::Module(start))
};

/// One cgroup or service.
#[derive(Debug, PartialEq, Eq)]
pub struct Cgroup {
    /// The type of its charts, as `cgroup_web` or `systemd_ssh`.
    pub name: Box<str>,
    pub is_service: bool,
}

impl Cgroup {
    /// The name without what the daemon put before it.
    pub fn label(&self) -> &str {
        let prefix = if self.is_service {
            "systemd_"
        } else {
            "cgroup_"
        };
        self.name.strip_prefix(prefix).unwrap_or(&self.name)
    }
}

/// What the daemon told last.
#[derive(Debug, Default)]
pub struct Known {
    pub all: Vec<Arc<Cgroup>>,
    processes: FxHashMap<u32, Arc<Cgroup>>,
}

impl Known {
    /// `cgroups` have the path of their list of processes.
    pub fn new(cgroups: impl IntoIterator<Item = (Cgroup, PathBuf)>) -> Self {
        let mut known = Self::default();
        for (cgroup, path) in cgroups {
            // it may be gone by now
            let Ok(processes) = fs::read_to_string(path) else {
                continue;
            };
            let cgroup = Arc::new(cgroup);
            known.processes.extend(
                processes
                    .lines()
                    .filter_map(|line| Some((line.parse().ok()?, cgroup.clone()))),
            );
            known.all.push(cgroup);
        }
        known
    }

    pub fn of(&self, process: u32) -> Option<&Arc<Cgroup>> {
        self.processes.get(&process)
    }
}

/// Where the module puts its answers and the others find them.
#[derive(Debug, Default)]
pub struct Cgroups(Mutex<Arc<Known>>);

impl Cgroups {
    pub fn known(&self) -> Arc<Known> {
        self.lock().clone()
    }
    pub fn set(&self, known: Known) {
        *self.lock() = Arc::new(known);
    }
    fn lock(&self) -> std::sync::MutexGuard<'_, Arc<Known>> {
        self.0.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

struct Asking {
    env: Env<Shared>,
    client: CgroupsClient,
}

fn start(env: &Env<Shared>) -> Result<Box<dyn Module>, Failure> {
    let Some((directory, token)) = env.shared().service.clone() else {
        return Err(Failure::disable(
            "no daemon started us, so nobody knows the cgroups",
        ));
    };
    let config = ClientConfig {
        supported_profiles: PROFILE_BASELINE | PROFILE_SHM_HYBRID | PROFILE_SHM_FUTEX,
        preferred_profiles: PROFILE_SHM_FUTEX,
        auth_token: token,
        ..ClientConfig::default()
    };
    let mut client = CgroupsClient::new(&directory, SERVICE, config);
    client.set_call_timeout(TIMEOUT_MS);
    Ok(Box::new(Asking {
        env: env.clone(),
        client,
    }))
}

impl Module for Asking {
    fn every(&self) -> u32 {
        EVERY
    }

    fn collect(&mut self, _: &Cx<'_>) -> Result<(), Failure> {
        if !self.client.ready() {
            self.client.refresh();
        }
        let answer = self.client.call_snapshot().map_err(|error| {
            Failure::Skip(format!("the daemon does not tell its cgroups: {error:?}"))
        })?;
        let mut cgroups = Vec::new();
        for at in 0..answer.item_count {
            let Ok(item) = answer.item(at) else { continue };
            let (Ok(name), Ok(path)) = (item.name.as_str(), item.path.as_str()) else {
                continue;
            };
            if item.enabled != 0 && !name.is_empty() {
                let cgroup = Cgroup {
                    name: name.into(),
                    is_service: item.options & IS_SERVICE != 0,
                };
                cgroups.push((cgroup, Path::new(path).to_owned()));
            }
        }
        // the daemon has none while it starts; those that are known stay until it has
        if !cgroups.is_empty() {
            self.env.shared().cgroups.set(Known::new(cgroups));
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn processes_are_found_by_the_lists() {
        let directory = tempfile::tempdir().unwrap();
        let list = |name: &str, text: &str| {
            let path = directory.path().join(name);
            fs::write(&path, text).unwrap();
            path
        };
        let cgroup = |name: &str, is_service| Cgroup {
            name: name.into(),
            is_service,
        };
        let known = Known::new([
            (cgroup("cgroup_web", false), list("a", "1\n22\n")),
            (cgroup("systemd_ssh", true), list("b", "3\n")),
            (cgroup("cgroup_gone", false), directory.path().join("c")),
        ]);
        assert_eq!(known.all.len(), 2);
        assert_eq!(known.of(22).unwrap().label(), "web");
        assert_eq!(known.of(3).unwrap().label(), "ssh");
        assert!(known.of(4).is_none());
    }
}
