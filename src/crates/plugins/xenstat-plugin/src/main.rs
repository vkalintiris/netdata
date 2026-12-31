// SPDX-License-Identifier: GPL-3.0-or-later
//! `xenstat.plugin`: a Xen host and its domains, as charts. It runs in dom0, with the rights of root.
//!
//! libxenstat ([`library`], loaded when the plugin starts) reads the hypervisor, xenstore and the backends of dom0.
//! [`source`] takes one [`snapshot`] of all of it at each tick and adds the UUIDs ([`uuid`]). [`charts`] makes the
//! charts from it. Where there is no Xen or no library of it, the plugin disables itself.

#![deny(unsafe_code)]

mod charts;
#[allow(unsafe_code)]
mod library;
mod snapshot;
mod source;
mod uuid;

use std::path::Path;

use nd_plugin::{About, Env, FOUR_HOURS, Failure, Module, ModuleDef, Start, Unknown, run};

const ABOUT: About = About {
    name: "xenstat.plugin",
    summary: "Xen host and domain statistics",
    unknown: Unknown::Ignore,
    // libxenstat and what it uses may leak
    restart_after: Some(FOUR_HOURS),
    ..About::DEFAULT
};

const MODULE: ModuleDef = ModuleDef {
    module: "",
    ..ModuleDef::new("xenstat.plugin", "xenstat", Start::Module(start))
};

fn start(env: &Env) -> Result<Box<dyn Module>, Failure> {
    // not under a host prefix: the libraries read /sys and /proc of where they run
    let host = source::XenHost::open(Path::new("/sys/hypervisor")).map_err(|error| {
        // the framework says it too, but only at the level of information
        tracing::error!("{error}");
        Failure::disable(error)
    })?;
    Ok(Box::new(charts::Collector::new(env, host)))
}

fn main() {
    run(&ABOUT, |mut plugin| {
        plugin.arguments(|_, _| Ok(false))?;
        plugin.collect(&[MODULE], ())
    })
}
