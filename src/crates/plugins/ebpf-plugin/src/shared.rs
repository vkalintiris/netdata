// SPDX-License-Identifier: GPL-3.0-or-later
//! What the modules have in common.

use std::sync::{Mutex, MutexGuard, PoisonError};

use nd_plugin::{Failure, Number};

use crate::{
    config::Settings,
    programs::{InKernel, Opened, Programs, Subject},
    scopes::{apps::Apps, cgroups::Cgroups},
};

pub struct Shared {
    pub programs: Programs,
    /// Those that are switched on.
    pub modules: Vec<Active>,
    pub apps: Apps,
    pub cgroups: Cgroups,
    /// The directory and the token of the services of the daemon; None without a daemon.
    pub service: Option<(String, u64)>,
    /// Whether to draw charts about the plugin itself.
    pub internals_monitoring: bool,
}

/// A module that is switched on, and what the plugin tells about it.
pub struct Active {
    pub name: &'static str,
    pub settings: Settings,
    /// One for each file that was loaded.
    opened: Mutex<Vec<InKernel>>,
    /// Rows for processes in the kernel, and how many came and went.
    pub rows: Number,
    pub inserted: Number,
    pub removed: Number,
}

impl Active {
    pub fn new(name: &'static str, settings: Settings) -> Self {
        Self {
            name,
            settings,
            opened: Mutex::default(),
            rows: Number::default(),
            inserted: Number::default(),
            removed: Number::default(),
        }
    }

    pub fn opened(&self) -> MutexGuard<'_, Vec<InKernel>> {
        self.opened.lock().unwrap_or_else(PoisonError::into_inner)
    }

    pub fn is_open(&self) -> bool {
        !self.opened().is_empty()
    }

    /// `rows` were read, `inserted` of them for the first time, and `removed` were taken away after that.
    pub fn count_rows(&self, rows: usize, inserted: usize, removed: usize) {
        self.rows.set(rows.saturating_sub(removed) as u64);
        self.inserted.set(self.inserted.get() + inserted as u64);
        self.removed.set(self.removed.get() + removed as u64);
    }
}

impl Shared {
    pub fn module(&self, name: &str) -> Result<&Active, Failure> {
        let mut modules = self.modules.iter();
        modules
            .find(|module| module.name == name)
            .ok_or_else(|| Failure::disable("it is switched off"))
    }

    /// Loads programs of the module `name`. They count as long as the result lives.
    pub fn open(&self, name: &str, subject: &Subject<'_>) -> Result<Opened, Failure> {
        let module = self.module(name)?;
        let opened = self.programs.open(subject, &module.settings)?;
        module.opened().push(opened.in_kernel());
        Ok(opened)
    }
}
