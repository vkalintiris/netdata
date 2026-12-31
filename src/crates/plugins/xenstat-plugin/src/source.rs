// SPDX-License-Identifier: GPL-3.0-or-later
//! Snapshots of the host this program runs on.

use std::fmt;
use std::fs;
use std::path::{Path, PathBuf};

use crate::library::{LoadError, XenStat, XenStore};
use crate::snapshot::{Snapshot, Source};
use crate::uuid::{self, Uuids};

#[derive(Debug)]
pub enum OpenError {
    /// The kernel does not say which hypervisor it runs on as Xen does.
    NotXen,
    Library(LoadError),
}

impl fmt::Display for OpenError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::NotXen => {
                f.write_str("this is not a Xen host: /sys/hypervisor/version is missing")
            }
            Self::Library(error) => error.fmt(f),
        }
    }
}

/// The release of the running hypervisor, from the directory `/sys/hypervisor`.
pub fn xen_version(hypervisor: &Path) -> Option<(u32, u32)> {
    let number = |name: &str| -> Option<u32> {
        fs::read_to_string(hypervisor.join("version").join(name))
            .ok()?
            .trim()
            .parse()
            .ok()
    };
    Some((number("major")?, number("minor")?))
}

pub struct XenHost {
    stat: XenStat,
    store: XenStore,
    own_uuid: PathBuf,
    uuids: Uuids,
}

impl XenHost {
    pub fn open(hypervisor: &Path) -> Result<Self, OpenError> {
        let (major, minor) = xen_version(hypervisor).ok_or(OpenError::NotXen)?;
        let stat = XenStat::load(major, minor).map_err(OpenError::Library)?;
        let store = XenStore::load().map_err(OpenError::Library)?;
        Ok(Self {
            stat,
            store,
            own_uuid: hypervisor.join("uuid"),
            uuids: Uuids::default(),
        })
    }
}

impl Source for XenHost {
    fn snapshot(&mut self) -> Option<Snapshot> {
        let Self {
            stat,
            store,
            own_uuid,
            uuids,
        } = self;
        let snapshot = stat.snapshot(|id| {
            uuids.resolve(id, uuid::of_domain(id, own_uuid, |path| store.read(&path)))
        })?;
        uuids.retain(|id| snapshot.domains.iter().any(|domain| domain.id == id));
        Some(snapshot)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_version_is_that_of_the_hypervisor() {
        let directory = tempfile::tempdir().unwrap();
        assert_eq!(xen_version(directory.path()), None);
        assert!(matches!(
            XenHost::open(directory.path()),
            Err(OpenError::NotXen)
        ));

        fs::create_dir(directory.path().join("version")).unwrap();
        fs::write(directory.path().join("version/major"), "4\n").unwrap();
        fs::write(directory.path().join("version/minor"), "17\n").unwrap();
        assert_eq!(xen_version(directory.path()), Some((4, 17)));
    }
}
