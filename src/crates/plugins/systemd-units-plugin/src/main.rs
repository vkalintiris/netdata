// SPDX-License-Identifier: GPL-3.0-or-later
//! `systemd-units.plugin`: the `systemd-list-units` Function, which shows the units that systemd
//! has loaded, with their states.
//!
//! The way of the data, for each call: `systemd` asks the manager over the system bus for the
//! list of units and then for a few properties of each, into `unit` records; `severity` judges
//! each record; `table` writes the response. `bus` makes the connection. Nothing is kept between calls, and nothing is
//! collected between them. `function` is what `nd-plugin` calls, on a thread that may block.
//!
//! `debug-units` prints one response and exits, to try it by hand.

mod bus;
mod function;
mod severity;
mod systemd;
mod table;
mod unit;

use std::path::Path;

use nd_plugin::{About, End, Plugin, Unknown, run};

const BUS_VARIABLE: &str = "DBUS_SYSTEM_BUS_ADDRESS";

const ABOUT: About = About {
    name: "systemd-units.plugin",
    summary: "The units of systemd, as a Function",
    options: "  debug-units             print one response of the Function and exit\n",
    unknown: Unknown::IgnoreAfterFirst,
    variables: &[BUS_VARIABLE],
    ..About::DEFAULT
};

fn main() {
    run(&ABOUT, body)
}

fn body(mut plugin: Plugin) -> Result<(), End> {
    let mut once = false;
    plugin.arguments(|argument, _| {
        let is_ours = argument == "debug-units";
        once |= is_ours;
        Ok(is_ours)
    })?;
    let bus_address = plugin
        .environment
        .get(BUS_VARIABLE)
        .unwrap_or(bus::DEFAULT_ADDRESS)
        .to_string();
    if !once {
        // the bus may start later than the daemon, but not without systemd
        let possible = ["/run/systemd/system", "/run/dbus/system_bus_socket"];
        let is_told = plugin.environment.get(BUS_VARIABLE).is_some();
        if !is_told && !possible.iter().any(|path| Path::new(path).exists()) {
            return Err(End::disable("systemd does not run here"));
        }
        return plugin.collect_and_answer(&[], (), |_| function::functions(bus_address));
    }
    let mut answer = function::units_once(&bus_address);
    if answer.status != 200 {
        return Err(End::failed(String::from_utf8_lossy(&answer.body)));
    }
    answer.body.push(b'\n');
    plugin.output.send(&answer.body);
    Ok(())
}
