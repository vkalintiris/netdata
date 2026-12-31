// SPDX-License-Identifier: GPL-3.0-or-later
//! `apps.plugin`: what applications, users and groups of users take of the machine.
//!
//! It looks at all processes at each tick, and adds them up in *targets*: groups of `apps_groups.conf` and other programs,
//! users, and groups of users. Each target has charts. The Function `processes` shows the processes themselves.
//!
//! The way of the data, from `/proc` to the daemon:
//!
//! ```text
//! system ──▶ scan ───────▶ assign ─────▶ usage ──▶ charts ──▶ daemon
//! (reads)    (processes,   (a target     (sums of
//!             rates)        for each)     targets)
//!               ▲ │
//!   cgroups ────┘ └─▶ function, lookup, jvm, print
//! ```
//!
//! | Module | What it does |
//! |---|---|
//! | [`system`] | Asks the operating system. One module for each system; nothing else knows `/proc`. |
//! | [`scan`], [`table`], [`process`] | Keep the tree of processes. [`counters`] are the numbers of a process, and rates. |
//! | [`files`] | Knows what each open file is, and who has it open. |
//! | [`identity`], [`pattern`], [`paths`], [`groups`] | The name of a process, and the group of `apps_groups.conf` that it is in. |
//! | [`targets`], [`assign`], [`usage`] | Give each process its targets, and sum up. [`names`] has the names of users. |
//! | [`normalize`], [`proportion`], [`ebpf`] | Correct processor time to that of the whole system, estimate shared memory, and take what the eBPF plugin counted. |
//! | [`cgroups`], [`lookup`], [`ipc`] | Ask the daemon which container a process is in, and answer other plugins about processes. |
//! | [`jvm`] | Hands Java virtual machines to the library `apps-jvm`, and shows what it finds. |
//! | [`apps`] | All of that together, brought up to date once for each tick. |
//! | [`aside`] | Asks the system on another thread what it may never answer. |
//! | [`collector`] | What runs while the plugin collects. [`options`] are its arguments, [`caller`] keeps its rights from its caller. |
//!
//! A process that ends leaves its processor time to its parent, all at once. `Settlement` in [`process`] keeps that from
//! being counted twice.

#![forbid(unsafe_code)]
#![cfg_attr(
    not(test),
    deny(
        clippy::unwrap_used,
        clippy::expect_used,
        clippy::indexing_slicing,
        clippy::panic
    )
)]

mod apps;
mod aside;
mod assign;
mod caller;
mod cgroups;
mod charts;
mod collector;
mod counters;
mod ebpf;
mod files;
mod function;
mod groups;
mod identity;
mod ipc;
mod jvm;
mod lookup;
mod names;
mod normalize;
mod options;
mod paths;
mod pattern;
mod print;
mod process;
mod proportion;
mod scan;
mod system;
mod table;
mod targets;
mod usage;

use nd_plugin::{About, End, Environment, Plugin, run};

use crate::{
    apps::Apps,
    groups::Groups,
    names::Names,
    options::{Mode, Settings, USAGE},
    system::Host,
};

const ABOUT: About = About {
    name: "apps.plugin",
    summary: "Resource usage of applications, users and groups of users",
    options: USAGE,
    ..About::DEFAULT
};

fn main() {
    run(&ABOUT, |mut plugin| {
        let settings = Settings::read(&mut plugin)?;
        if settings.mode == Mode::TestPermissions {
            return Err(match system::check_rights() {
                Ok(()) => End::Answer("OK\n".into()),
                Err(error) => End::failed(error),
            });
        }
        let mut apps = prepare(&plugin, settings)?;
        match settings.mode {
            Mode::Print => {
                apps.update().map_err(End::failed)?;
                Err(End::Answer(print::tree(&apps)))
            }
            Mode::ProfileSpeed => collector::profile(&plugin, apps),
            _ => collector::run(plugin, apps),
        }
    })
}

fn prepare(plugin: &Plugin, settings: Settings) -> Result<Apps<Host>, End> {
    if let Err(error) = system::check_rights() {
        tracing::error!(
            "no rights to read the disk I/O and the open files of other users: {error}. The program needs the \
             capabilities cap_dac_read_search and cap_sys_ptrace, or to be of root with mode 4750"
        );
    }
    let groups = read_groups(&plugin.environment)?;
    let host = Host::new(&plugin.host_prefix, settings.guests).map_err(End::disable)?;
    let names = Names::new(&plugin.host_prefix);
    Ok(Apps::new(
        host,
        groups,
        names,
        settings,
        plugin.update_every,
    ))
}

/// The groups of the user, or else those that came with Netdata.
fn read_groups(environment: &Environment) -> Result<Groups, End> {
    let mut reasons = Vec::new();
    for directory in [
        environment.user_config_dir(),
        environment.stock_config_dir(),
    ] {
        match Groups::read(&directory) {
            Ok(groups) => return Ok(groups),
            Err(error) => reasons.push(format!("in '{}': {error}", directory.display())),
        }
    }
    Err(End::Failed(format!(
        "cannot read apps_groups.conf {}",
        reasons.join(", ")
    )))
}
