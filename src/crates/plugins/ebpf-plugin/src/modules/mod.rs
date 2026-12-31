// SPDX-License-Identifier: GPL-3.0-or-later
//! What is counted: one file for each subject.

pub mod about;
mod counted;
mod disk;
mod filesystem;
mod hardirq;
mod histogram;
mod mdflush;
mod mount;
mod oomkill;
mod process;
mod shm;
mod softirq;
mod swap;
mod sync;
mod vfs;

use nd_plugin::{ModuleDef, Start, StartModule};

use crate::Shared;

/// A module that the configuration knows.
pub struct ModuleEntry {
    /// In `[ebpf programs]`, in the name of its own file, as an argument, and in its charts.
    pub name: &'static str,
    /// Without a word in the configuration.
    pub is_on: bool,
    /// It has a table with a row for each process.
    pub has_rows: bool,
    pub start: StartModule<Shared>,
}

/// In the order in which they start.
pub static MODULES: [ModuleEntry; 12] = [
    ModuleEntry {
        name: "process",
        is_on: true,
        has_rows: true,
        start: process::start,
    },
    ModuleEntry {
        name: "sync",
        is_on: true,
        has_rows: false,
        start: sync::start,
    },
    ModuleEntry {
        name: "swap",
        is_on: false,
        has_rows: true,
        start: swap::start,
    },
    ModuleEntry {
        name: "vfs",
        is_on: false,
        has_rows: true,
        start: vfs::start,
    },
    ModuleEntry {
        name: "filesystem",
        is_on: false,
        has_rows: false,
        start: filesystem::start,
    },
    ModuleEntry {
        name: "disk",
        is_on: false,
        has_rows: false,
        start: disk::start,
    },
    ModuleEntry {
        name: "mount",
        is_on: true,
        has_rows: false,
        start: mount::start,
    },
    ModuleEntry {
        name: "hardirq",
        is_on: true,
        has_rows: false,
        start: hardirq::start,
    },
    ModuleEntry {
        name: "softirq",
        is_on: true,
        has_rows: false,
        start: softirq::start,
    },
    ModuleEntry {
        name: "oomkill",
        is_on: true,
        has_rows: true,
        start: oomkill::start,
    },
    ModuleEntry {
        name: "shm",
        is_on: true,
        has_rows: true,
        start: shm::start,
    },
    ModuleEntry {
        name: "mdflush",
        is_on: false,
        has_rows: false,
        start: mdflush::start,
    },
];

impl ModuleEntry {
    pub fn definition(&self) -> ModuleDef<Shared> {
        ModuleDef::new("ebpf.plugin", self.name, Start::Module(self.start))
    }
}
