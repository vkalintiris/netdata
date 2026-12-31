// SPDX-License-Identifier: GPL-3.0-or-later
//! The Functions of the collectors, and their registration. What the modules publish for them is in
//! [`Shared`](crate::Shared).

use std::{
    sync::Arc,
    time::{SystemTime, UNIX_EPOCH},
};

use nd_functions::{Access, Definition, HostFunctions, Origin, Reply, local, status};

use super::{cgroups, diskspace, diskstats, network_protocols};
pub use super::{diskspace::MountPointsTable, diskstats::BlockDevicesTable};
use crate::{ModuleDef, Setup, register_network_interfaces};

/// The answer of `systemd-services` when `services`, of `containers-vms` otherwise. `now` is in seconds since the epoch.
pub fn cgroups_table(setup: &Setup, services: bool, hostname: &str, now: i64) -> Vec<u8> {
    cgroups::table(setup, services, hostname, now)
}

fn now_seconds() -> i64 {
    let now = SystemTime::now().duration_since(UNIX_EPOCH);
    now.map_or(0, |now| i64::try_from(now.as_secs()).unwrap_or(i64::MAX))
}

fn add(
    host: &HostFunctions,
    name: &str,
    help: &str,
    priority: i32,
    body: impl Fn(i64) -> Vec<u8> + Send + Sync + 'static,
) {
    let definition = Definition {
        name: name.as_bytes(),
        help: help.as_bytes(),
        tags: b"top",
        timeout_s: 10,
        priority,
        version: 0,
        // anonymous data
        access: Access::ANY,
    };
    let provider = local(move |_| Reply::json(status::OK, body(now_seconds())));
    host.register(Origin::Daemon, definition, provider);
}

/// Registers the Functions for this host. `block-devices`, `mount-points`, `containers-vms` and `systemd-services` depend on
/// the switches of their modules, `network-interfaces` and `network-protocols` on that of `/proc`.
pub fn register(setup: &Arc<Setup>, host: &HostFunctions, hostname: &str) {
    let on = |module: &ModuleDef| module.is_on(&*setup.options);
    if on(&diskstats::MODULE) {
        let (setup, hostname) = (setup.clone(), hostname.to_owned());
        add(host, "block-devices", diskstats::HELP, 0, move |now| {
            BlockDevicesTable::read(&setup).to_json(&hostname, now)
        });
    }
    if on(&diskspace::MODULE) {
        let (setup, hostname) = (setup.clone(), hostname.to_owned());
        add(host, "mount-points", diskspace::HELP, 0, move |now| {
            MountPointsTable::read(&setup).to_json(&hostname, now)
        });
    }
    if on(&cgroups::MODULE) {
        // a half and a third of the default: they are listed before the others
        for (name, help, services, priority) in [
            ("containers-vms", cgroups::CONTAINERS_HELP, false, 50),
            ("systemd-services", cgroups::SERVICES_HELP, true, 33),
        ] {
            let (setup, hostname) = (setup.clone(), hostname.to_owned());
            add(host, name, help, priority, move |now| {
                cgroups_table(&setup, services, &hostname, now)
            });
        }
    }
    if setup.options.boolean("plugins", "proc", true) {
        register_network_interfaces(host, setup, hostname.to_owned());
        network_protocols::register(setup, host);
    }
}
