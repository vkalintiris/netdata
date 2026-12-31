// SPDX-License-Identifier: GPL-3.0-or-later
//! `freeipmi.plugin`: the sensors of the management controller (BMC) of a server, and the number of entries in its event
//! log. It asks the controller of this host through the kernel or the chips of the machine, for which it needs root, or
//! that of another host over the network.
//!
//! The talking is done by FreeIPMI's `libipmimonitoring`, loaded at run time.
//!
//! ```text
//! controller ─▶ libipmimonitoring ─▶ session ─▶ collect (two threads) ─▶ store (inventory, event count)
//!                  (ffi)                                                    │
//!                                                        modules ─▶ charts ◀┤
//!                                                                 function ◀┘
//! ```
//!
//! A read takes seconds, so it happens in threads of its own, at a frequency that the program measures at its start. The
//! rest (ticks, the protocol, keep-alives, the end) is `nd-plugin`, and waits for no controller.

#![deny(unsafe_code)]

mod bmc;
mod charts;
mod collect;
#[allow(unsafe_code)]
mod ffi;
mod function;
mod inventory;
mod modules;
mod options;
mod sensor;
mod session;
mod title;

use std::{ffi::OsString, path::PathBuf, time::SystemTime};

use nd_plugin::{About, Answer, End, FOUR_HOURS, Function, Functions, HttpAccess, Plugin, run};

use crate::{
    collect::{Health, Store},
    ffi::{Ipmi, LoadError},
    inventory::Inventory,
    modules::App,
    options::{Action, MIN_SENSORS_EVERY},
};

const ABOUT: About = About {
    name: "freeipmi.plugin",
    summary: "Sensors and events of the management controller (IPMI)",
    options: options::USAGE,
    every: MIN_SENSORS_EVERY,
    restart_after: Some(FOUR_HOURS),
    ..About::DEFAULT
};

fn main() {
    run(&ABOUT, start)
}

fn start(mut plugin: Plugin) -> Result<(), End> {
    let words: Vec<OsString> = std::env::args_os().collect();
    let line = options::parse(words.iter().skip(1).cloned());
    match line.action {
        Action::Version => return Err(End::Answer(format!("{} {}\n", ABOUT.name, ABOUT.version))),
        Action::Help => return Err(End::Usage(String::new())),
        Action::Collect => {}
    }
    // the words were read above; `debug` also has to reach the logger
    plugin.arguments(|word, more| {
        if options::takes_value(word) {
            more.next();
        }
        Ok(word != "debug")
    })?;
    if let Err(error) = title::hide(&words, &line.secrets) {
        tracing::error!("cannot hide the connection settings in the process list: {error}");
    }
    for complaint in &line.complaints {
        tracing::error!("{complaint}");
    }

    let options = line.options;
    plugin.update_every = options.sensors_every;
    if !options.restart {
        plugin.about.restart_after = None;
    }
    let ipmi = match Ipmi::load(options.debug) {
        Ok(ipmi) => ipmi,
        Err(LoadError::Missing(why)) => {
            tracing::error!("cannot load libipmimonitoring of FreeIPMI: {why}");
            plugin.output.send(b"DISABLE\n");
            return Ok(());
        }
        Err(LoadError::Init(why)) => {
            return Err(End::failed(format!("ipmi_monitoring_init: {why}")));
        }
    };

    let cache_directory = options.sdr_cache_dir.clone().unwrap_or_else(|| {
        PathBuf::from(
            plugin
                .environment
                .get("NETDATA_CACHE_DIR")
                .unwrap_or("/tmp"),
        )
    });
    let modules = modules::modules(options.events);
    let app = App {
        ipmi,
        store: Store::new(Inventory::new(
            options.ignore.clone(),
            options.ignore_status.clone(),
        )),
        cache_directory,
        output: plugin.output.clone(),
        options,
    };

    plugin.collect_and_answer(&modules, app, |setup| {
        let setup = setup.clone();
        let answer = move |call: &nd_plugin::Call| {
            let sensors = setup.shared.store.sensors();
            if sensors.feed.health != Health::Running {
                return Answer::error(503, "the sensors are not read yet");
            }
            let info = call.arguments.iter().any(|word| word == "info");
            let now = SystemTime::now()
                .duration_since(SystemTime::UNIX_EPOCH)
                .map_or(0, |since| since.as_secs());
            let every = setup.update_every;
            let body = function::answer(
                sensors.inventory.sensors().values(),
                info,
                every,
                i64::try_from(now).unwrap_or(i64::MAX),
            );
            Answer::json(body, every.into())
        };
        Functions::new(vec![
            Function::new(function::NAME, function::HELP, answer)
                .access(HttpAccess::empty())
                .timeout(5),
        ])
    })
}
