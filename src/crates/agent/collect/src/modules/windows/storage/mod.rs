// SPDX-License-Identifier: GPL-3.0-or-later
//! Disks: [`disks`] are the physical ones, [`volumes`] is the space on what is mounted, whose names come from the
//! [`registry`]. Users have one option and one section for both, but the volumes have a thread of their own, as they wait a
//! moment for one that is slow.

mod disks;
mod registry;
/// What asks Windows.
#[cfg(windows)]
mod system;
/// For the tests on other systems: a machine without disks.
#[cfg(not(windows))]
mod system {
    use std::{io, path::Path, sync::Arc};

    use super::{disks::Model, registry::Scan, volumes::Look, volumes::Machine};

    struct Nothing;

    impl Machine for Nothing {
        fn scan(&self) -> io::Result<Scan> {
            Ok(Scan::default())
        }
        fn look(&self, _: &Path) -> io::Result<Look> {
            Err(io::ErrorKind::NotFound.into())
        }
    }

    pub(super) fn machine() -> Arc<dyn Machine> {
        Arc::new(Nothing)
    }
    pub(super) fn models() -> io::Result<Vec<Model>> {
        Ok(Vec::new())
    }
}
#[cfg(test)]
mod tests;
mod volumes;

use super::{ModuleDef, windows_module};

pub(super) const DISKS: ModuleDef = windows_module::<disks::Disks>("PerflibStorage");
pub(super) const VOLUMES: ModuleDef = ModuleDef {
    job: "PerflibStorage volumes",
    thread: "P[windows disks]",
    ..windows_module::<volumes::Volumes>("PerflibStorage")
};
