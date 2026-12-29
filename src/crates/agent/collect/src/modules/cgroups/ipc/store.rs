// SPDX-License-Identifier: GPL-3.0-or-later
//! What the services answer from: one scan, with what has to be looked up in the file system once.

use std::{
    collections::HashMap,
    os::unix::{ffi::OsStrExt, fs::MetadataExt},
    path::PathBuf,
    sync::{Arc, Mutex, OnceLock, PoisonError},
};

use crate::modules::cgroups::{Cgroup, Hierarchy, Registry, Snapshot, directory};

/// The longest name and path that the C daemon sends.
const NAME_MAX: usize = 254;
const PATH_MAX: usize = 4095;

/// One cgroup as the snapshot service sends it.
#[derive(Debug)]
pub(super) struct Entry {
    pub hash: u32,
    pub options: u32,
    pub enabled: u32,
    pub name: Vec<u8>,
    /// Its `cgroup.procs`; empty when it has none.
    pub procs: Vec<u8>,
}

fn fnv1a(bytes: &[u8]) -> u32 {
    bytes.iter().fold(0x811c_9dc5, |hash, byte| {
        (hash ^ u32::from(*byte)).wrapping_mul(0x0100_0193)
    })
}

fn cut(mut bytes: Vec<u8>, most: usize) -> Vec<u8> {
    bytes.truncate(most);
    bytes
}

impl Entry {
    fn of(cgroup: &Cgroup, hierarchy: &Hierarchy) -> Self {
        let name = cut(cgroup.ipc_name().into_bytes(), NAME_MAX);
        let procs = hierarchy.procs_files(&cgroup.id).find(|path| path.exists());
        Self {
            hash: fnv1a(&name),
            options: cgroup.options(hierarchy.is_unified()),
            enabled: u32::from(cgroup.is_enabled() && procs.is_some()),
            name,
            procs: procs.map_or_else(Vec::new, |path| {
                cut(path.as_os_str().as_bytes().to_vec(), PATH_MAX)
            }),
        }
    }
}

/// The directories under which a cgroup is looked for, the preferred one first.
pub(super) fn bases(hierarchy: &Hierarchy) -> Vec<&PathBuf> {
    let found = match hierarchy {
        Hierarchy::Unified(base) => [base.as_ref(), None, None, None],
        Hierarchy::Legacy {
            cpuacct,
            cpuset,
            blkio,
            memory,
            ..
        } => [
            cpuacct.as_ref(),
            Some(cpuset),
            blkio.as_ref(),
            memory.as_ref(),
        ],
    };
    found.into_iter().flatten().collect()
}

/// The directory of a cgroup as the kernel knows it.
pub(super) type Identity = (u64, u64);

pub(super) fn identity(path: &std::path::Path) -> Option<Identity> {
    std::fs::metadata(path)
        .ok()
        .map(|meta| (meta.dev(), meta.ino()))
}

pub(super) struct Store {
    pub snapshot: Arc<Snapshot>,
    by_id: HashMap<Vec<u8>, usize>,
    entries: OnceLock<Vec<Entry>>,
    /// None for a directory that two have.
    identities: OnceLock<HashMap<Identity, Option<usize>>>,
}

impl Store {
    pub fn new(snapshot: Arc<Snapshot>) -> Self {
        let by_id = snapshot
            .cgroups
            .iter()
            .enumerate()
            .map(|(at, cgroup)| (cgroup.id.as_bytes().to_vec(), at))
            .collect();
        Self {
            snapshot,
            by_id,
            entries: OnceLock::new(),
            identities: OnceLock::new(),
        }
    }

    pub fn entries(&self) -> &[Entry] {
        self.entries.get_or_init(|| {
            let cgroups = self.snapshot.cgroups.iter();
            cgroups
                .map(|cgroup| Entry::of(cgroup, &self.snapshot.hierarchy))
                .collect()
        })
    }

    pub fn find(&self, id: &[u8]) -> Option<&Arc<Cgroup>> {
        self.by_id
            .get(id)
            .and_then(|at| self.snapshot.cgroups.get(*at))
    }

    /// The only cgroup with this directory.
    pub fn find_identity(&self, wanted: Identity) -> Option<&Arc<Cgroup>> {
        let identities = self.identities.get_or_init(|| {
            let bases = bases(&self.snapshot.hierarchy);
            let mut found = HashMap::new();
            for (at, cgroup) in self.snapshot.cgroups.iter().enumerate() {
                let mut directories = bases.iter().map(|base| directory(base, &cgroup.id));
                if let Some(of) = directories.find_map(|path| identity(&path)) {
                    found
                        .entry(of)
                        .and_modify(|at| *at = None)
                        .or_insert(Some(at));
                }
            }
            found
        });
        let at = (*identities.get(&wanted)?)?;
        self.snapshot.cgroups.get(at)
    }
}

/// The store of the last scan, shared by all workers of both services.
#[derive(Default)]
pub(super) struct Stores(Mutex<Option<Arc<Store>>>);

impl Stores {
    pub fn last(&self, registry: &Registry) -> Arc<Store> {
        let snapshot = registry.snapshot();
        let mut last = self.0.lock().unwrap_or_else(PoisonError::into_inner);
        match &*last {
            // another worker may have taken a newer one meanwhile
            Some(store) if store.snapshot.generation >= snapshot.generation => store.clone(),
            _ => {
                let store = Arc::new(Store::new(snapshot));
                *last = Some(store.clone());
                store
            }
        }
    }
}
