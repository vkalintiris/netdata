// SPDX-License-Identifier: GPL-3.0-or-later
//! The programs and maps of one file system in the kernel.

use nd_plugin::{Env, Failure};

use super::{Counting, Counts, Loader, histograms};
use crate::{
    Shared,
    core::{self, Filesystem, Way},
    counters,
    kernel::Version,
    programs::{InKernel, Method, Opened, Subject, chain, unread},
};

/// The map of the CO-RE file; the legacy files name it after their file system.
const CORE_MAP: &str = "tbl_fs";
/// Btrfs reads files through a function that all file systems share until this kernel: programs there would count the reads of everything.
const BTRFS_READS_ITSELF: Version = Version::new(5, 10, 0);

pub struct Kernel {
    env: Env<Shared>,
    version: Version,
}

impl Kernel {
    pub fn new(env: &Env<Shared>) -> Result<Self, Failure> {
        Ok(Self {
            env: env.clone(),
            version: crate::kernel::Kernel::running()?.version,
        })
    }

    fn open(&self, filesystem: &'static Filesystem) -> Result<Programs, Failure> {
        let points = move |_: Way| core::filesystem(filesystem);
        let subject = Subject {
            legacy: filesystem.name,
            legacy_extras: &[],
            core: "filesystem",
            points: &points,
            processes: None,
        };
        let opened = self.env.shared().open("filesystem", &subject)?;
        let programs = Programs {
            env: self.env.clone(),
            in_kernel: opened.in_kernel(),
            map: match opened.method {
                Method::Core(_) => CORE_MAP.to_owned(),
                Method::Legacy => format!("tbl_{}", filesystem.name),
            },
            opened,
        };
        Ok(programs)
    }
}

impl Loader for Kernel {
    fn load(&mut self, filesystem: &'static Filesystem) -> Result<Box<dyn Counting>, Failure> {
        let programs = self.open(filesystem)?;
        let is_legacy = programs.opened.method == Method::Legacy;
        if is_legacy && filesystem.name == "btrfs" && self.version < BTRFS_READS_ITSELF {
            return Err(Failure::disable(
                "its reads cannot be told from those of others before Linux 5.10",
            ));
        }
        Ok(Box::new(programs))
    }

    /// The types of the kernel were read again for them; they take much memory.
    fn after_late_load(&mut self) {
        self.env.shared().programs.forget_types();
    }
}

struct Programs {
    env: Env<Shared>,
    opened: Opened,
    /// What the charts about the plugin were told about these programs.
    in_kernel: InKernel,
    map: String,
}

impl Counting for Programs {
    fn counts(&mut self) -> Result<Counts, Failure> {
        let map = self.opened.map(&self.map)?;
        let numbers = counters::array::<1>(map).map_err(|error| {
            tracing::debug!("{}: {}", self.map, chain(&error));
            unread(error)
        })?;
        Ok(histograms(&numbers))
    }
}

/// The charts about the plugin count only what is still loaded.
impl Drop for Programs {
    fn drop(&mut self) {
        let Ok(module) = self.env.shared().module("filesystem") else {
            return;
        };
        let mut opened = module.opened();
        if let Some(at) = opened.iter().position(|it| *it == self.in_kernel) {
            opened.swap_remove(at);
        }
    }
}
