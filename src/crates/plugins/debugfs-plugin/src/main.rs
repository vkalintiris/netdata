// SPDX-License-Identifier: GPL-3.0-or-later
//! `debugfs.plugin`: the metrics of the host that only root can read.
//!
//! | Module | Reads | Charts |
//! |---|---|---|
//! | [`extfrag`] | `/sys/kernel/debug/extfrag/extfrag_index` | fragmentation of memory, per NUMA node and zone |
//! | [`zswap`] | `/sys/kernel/debug/zswap/` | the compressed swap cache |
//! | [`powercap`] | `/sys/devices/virtual/powercap/` | power of the RAPL zones of Intel processors |
//! | [`sensors`] | `/sys/class/hwmon` through the crate `hwmon` | temperatures, fans, voltages..., and the Function `sensors` |
//! | [`audit`] | the audit subsystem, by netlink | its queue, lost events and settings |
//!
//! Each module reads its files at every tick into a sample, and tables of charts over the sample say what is sent. The crate
//! `nd-plugin` runs the modules and talks to the daemon. The sensors run on a thread of their own, since some chips answer
//! slowly.
//!
//! The program is installed with rights of root (capabilities `cap_dac_read_search` and `cap_audit_control`, else setuid), so
//! it writes nothing, and takes no path from its caller that others than root can change.

mod audit;
mod extfrag;
mod powercap;
mod rights;
mod sensors;
mod zswap;

use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use nd_plugin::{
    About, End, Environment, Function, Functions, HttpAccess, ModuleDef, Plugin, Unknown, run,
};

/// What the modules and the Function share. Only the sensors put something in it.
#[derive(Default)]
pub struct Shared {
    pub sensors: sensors::Store,
}

/// Where an absolute path of the host is seen from here, for what runs before there are modules.
pub fn under(host_prefix: &Path, path: &str) -> PathBuf {
    if host_prefix.as_os_str().is_empty() {
        path.into()
    } else {
        host_prefix.join(path.trim_start_matches('/'))
    }
}

const ABOUT: About = About {
    name: "debugfs.plugin",
    summary: "Metrics of the host that only root can read",
    options: "  test-permissions, -t    check that debugfs can be read, print OK and exit\n",
    // arguments of a newer or older netdata.conf must not stop the plugin
    unknown: Unknown::IgnoreAfterFirst,
    restart_after: Some(Duration::from_secs(86400)),
    ..About::DEFAULT
};

const MODULES: [ModuleDef<Shared>; 5] = [
    extfrag::MODULE,
    zswap::MODULE,
    powercap::MODULE,
    sensors::MODULE,
    audit::MODULE,
];

fn main() {
    run(&ABOUT, start)
}

fn start(mut plugin: Plugin) -> Result<(), End> {
    let mut test = false;
    plugin.arguments(|argument, _| {
        let is_test = matches!(argument, "-t" | "test-permissions");
        test |= is_test;
        Ok(is_test)
    })?;

    let extfrag = under(&plugin.host_prefix, extfrag::FILE);
    let can_read_debugfs = std::fs::read(&extfrag);
    if !rights::has_them() && can_read_debugfs.is_err() {
        return Err(End::failed(
            "debugfs.plugin needs cap_dac_read_search for /sys/kernel/debug and cap_audit_control for the audit subsystem, \
             or to run as root (chown root:netdata, chmod 4750)",
        ));
    }
    if test {
        return match can_read_debugfs {
            Ok(_) => Err(End::Answer("OK\n".into())),
            // the status that installers know for this
            Err(error) => Err(End::Status(
                2,
                format!("cannot read {}: {error}", extfrag.display()),
            )),
        };
    }

    let shared = Shared {
        sensors: sensors::Store::new(&plugin.environment),
    };
    // the Function is offered only where there are sensors
    let has_sensors = shared
        .sensors
        .has_sensors(&under(&plugin.host_prefix, "/sys"));
    let hostname = hostname(&plugin.environment);
    plugin.collect_and_answer(&MODULES, shared, |setup| {
        if !has_sensors {
            return Functions::default();
        }
        let setup = setup.clone();
        let answer = move |_: &nd_plugin::Call| {
            sensors::function::answer(&setup.shared.sensors, &hostname, Instant::now())
        };
        Functions::new(vec![
            Function::new(sensors::function::NAME, sensors::function::HELP, answer)
                .access(HttpAccess::ANONYMOUS_DATA)
                .timeout(10),
        ])
    })
}

fn hostname(environment: &Environment) -> String {
    environment
        .get("NETDATA_HOSTNAME")
        .unwrap_or("localhost")
        .to_owned()
}
