// SPDX-License-Identifier: GPL-3.0-or-later
//! The framework with small modules, through its public interface.

mod charts;
mod files;
#[cfg(unix)]
mod helper_processes;
mod perf;
mod schedule;

use nd_collect_framework::{ModuleDef, Start};

/// A module below a switch that all of them share.
pub const fn module(name: &'static str, start: Start) -> ModuleDef {
    ModuleDef {
        master_switch: Some(("plugins", "all")),
        switch_section: "all",
        own_section: "",
        ..ModuleDef::new("test.plugin", name, start)
    }
}
