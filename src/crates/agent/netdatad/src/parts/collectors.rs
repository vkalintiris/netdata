// SPDX-License-Identifier: GPL-3.0-or-later
//! What collects on this machine: the modules of `nd-collect` and the external plugins of `nd-process`.
//!
//! - Needs: the [`model`](super::model), functions, dynamic configuration, the `Spawner`, and the variables of children.
//! - Gives: nothing. `Remote` of each plugin is the way back for functions and configurations.
//! - Runs: threads of `nd-collect`: they must not be late, and reading `/proc` can block. The plugins are processes; a task
//!   of the runtime reads each. [`Supervisor`] restarts them.
//! - Start: last of all, when what they collect has somewhere to go. `DynCfg` must exist before the first plugin.
//! - Stop: [`Step::CollectorsStreaming`].

use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use nd_collect::{HostSink, Options, Setup, Toggle, modules};
use nd_config::{Config, OnDemand};
use nd_dyncfg::DynCfg;
use nd_functions::{Definition, Origin, Provider, Remote, Remover, Reply};
use nd_ingest::{Connect, Outward, PluginHandler, StdinLink};
use nd_model::{Host, Hosts};
use nd_plugin_proto::command::Config as ConfigLine;
use nd_process::Spawner;
use nd_process::plugins::{Plugin, PluginConfig, Settings as Plugins, Supervisor};
use uuid::Uuid;

use super::model::functions_of;
use crate::environment::Variables;
use crate::frame::Parts;
use crate::settings::Settings;
use crate::shutdown::Step;

/// A module that hangs in a system call is given up before the limit of the step, so that its name is known.
const PATIENCE: Duration = Duration::from_secs(10);

/// netdata.conf, as the collectors see it.
struct Conf(Arc<Config>);

fn on_demand(toggle: Toggle) -> OnDemand {
    match toggle {
        Toggle::No => OnDemand::No,
        Toggle::Yes => OnDemand::Yes,
        Toggle::Auto => OnDemand::Auto,
    }
}

impl Options for Conf {
    fn text(&self, section: &str, name: &str, default: &str) -> String {
        self.0.get(section, name, default)
    }
    fn boolean(&self, section: &str, name: &str, default: bool) -> bool {
        self.0.get_bool(section, name, default)
    }
    fn toggle(&self, section: &str, name: &str, default: Toggle) -> Toggle {
        match self.0.get_on_demand(section, name, on_demand(default)) {
            OnDemand::No => Toggle::No,
            OnDemand::Yes => Toggle::Yes,
            OnDemand::Auto => Toggle::Auto,
        }
    }
    fn number(&self, section: &str, name: &str, default: i64) -> i64 {
        self.0.get_number(section, name, default)
    }
    fn seconds(&self, section: &str, name: &str, default: i64) -> i64 {
        self.0.get_duration_seconds(section, name, default)
    }
    fn milliseconds(&self, section: &str, name: &str, default: i64) -> i64 {
        self.0.get_duration_ms(section, name, default)
    }
    fn exists(&self, section: &str, name: &str) -> bool {
        self.0.exists(section, name)
    }
    fn set_seconds(&self, section: &str, name: &str, value: i64) {
        self.0.set_duration_seconds(section, name, value);
    }
    fn set_milliseconds(&self, section: &str, name: &str, value: i64) {
        self.0.set_duration_ms(section, name, value);
    }
    fn move_option(&self, from: (&str, &str), to: (&str, &str)) {
        self.0.move_option(from, to);
    }
}

impl PluginConfig for Conf {
    fn exists(&self, section: &str, name: &str) -> bool {
        self.0.exists(section, name)
    }
    fn boolean(&self, section: &str, name: &str, default: bool) -> bool {
        self.0.get_bool(section, name, default)
    }
    fn seconds(&self, section: &str, name: &str, default: u32) -> u32 {
        let value = self.0.get_duration_seconds(section, name, default.into());
        u32::try_from(value).unwrap_or(default)
    }
    fn text(&self, section: &str, name: &str, default: &str) -> String {
        self.0.get(section, name, default)
    }
}

/// Connects each plugin that starts.
struct Joints {
    dyncfg: Arc<DynCfg>,
}

/// The way of one plugin to functions and configurations.
struct Outlet {
    dyncfg: Arc<DynCfg>,
    remote: Arc<Remote<StdinLink>>,
    provider: Arc<dyn Provider>,
}

impl Connect for Joints {
    type Out = Outlet;

    fn connect(&self, _: &Plugin, remote: &Arc<Remote<StdinLink>>) -> Outlet {
        Outlet {
            dyncfg: self.dyncfg.clone(),
            remote: remote.clone(),
            provider: remote.clone(),
        }
    }
}

impl Outward for Outlet {
    fn function_add(&mut self, host: &Arc<Host>, definition: Definition<'_>) {
        if let Some(functions) = functions_of(host) {
            // the registry logs what it refuses
            functions.register(Origin::Plugin, definition, self.provider.clone());
        }
    }
    fn function_del(&mut self, host: &Arc<Host>, _global: bool, name: &[u8]) {
        if let Some(functions) = functions_of(host) {
            functions.unregister(name, Remover::Plugin(&self.provider));
        }
    }
    fn function_result(&mut self, transaction: Uuid, reply: Reply) {
        self.remote.result(transaction, reply);
    }
    fn function_progress(&mut self, transaction: Uuid, done: u64, all: u64) {
        self.remote.progress_report(transaction, done, all);
    }
    fn config(&mut self, line: &ConfigLine<'_>) -> bool {
        self.dyncfg.config(line, &self.provider)
    }
    // only children send these
    fn stream_path(&mut self, _: &Arc<Host>, _: &[u8]) {}
    fn ml_model(&mut self, _: &Arc<Host>, _: &[u8]) {}
    fn claimed_id(&mut self, _: &Arc<Host>, _: Option<Uuid>) {}
}

pub struct Needs<'a> {
    pub settings: &'a Settings,
    pub hosts: &'a Arc<Hosts>,
    pub localhost: &'a Arc<Host>,
    pub dyncfg: &'a Arc<DynCfg>,
    pub spawner: &'a Spawner,
    pub variables: &'a Variables,
}

fn modules_of_this_host(parts: &mut Parts, needs: &Needs<'_>) {
    let Needs {
        settings,
        localhost,
        ..
    } = needs;
    let config = &settings.config;
    let prefix = PathBuf::from(config.get("global", "host access prefix", ""));
    let every = localhost.info().update_every;
    let setup = Setup::new(Arc::new(Conf(config.clone())), prefix, every);
    if let Some(kind) = localhost.labels().get("_virtualization") {
        // nobody set it before
        let _ = setup.shared.virtualization.set(kind.to_string());
    }
    let _ = setup.shared.child_environment.set(needs.variables.clone());
    let hostname = localhost.info().hostname.to_string();
    let sink = Arc::new(HostSink::new((*localhost).clone()));
    let running = nd_collect::start(modules::ALL, &setup, sink);
    if let Some(functions) = functions_of(localhost) {
        nd_collect::functions::register(&setup, &functions, &hostname);
        if settings.plugins.proc {
            nd_collect::register_network_interfaces(&functions, &setup, hostname);
            modules::network_protocols::register(&setup, &functions);
        }
    }
    parts.on_stop_blocking(Step::CollectorsStreaming, "collectors", move || {
        let hanging = running.stop(PATIENCE);
        if !hanging.is_empty() {
            tracing::error!("these collectors do not stop: {}", hanging.join(", "));
        }
    });
}

fn plugins(parts: &mut Parts, needs: &Needs<'_>) {
    let Needs { settings, .. } = needs;
    let config = &settings.config;
    let every = config.get_duration_seconds("plugins", "check for new plugins every", 60);
    let handler = PluginHandler::new(
        needs.hosts.clone(),
        Joints {
            dyncfg: needs.dyncfg.clone(),
        },
    );
    let supervisor = Supervisor::start(
        needs.spawner.clone(),
        Arc::new(Conf(config.clone())),
        Plugins {
            directories: settings.directories.plugins.clone(),
            scan_every: Duration::from_secs(u64::try_from(every).unwrap_or(0).max(1)),
            update_every: needs.localhost.info().update_every,
            ipmi_by_default: std::env::var_os("NETDATA_LISTENER_PORT").is_none(),
            environment: needs.variables.to_vec(),
        },
        Arc::new(handler),
    );
    parts.on_stop(Step::CollectorsStreaming, "plugins", move || {
        supervisor.shutdown()
    });
}

pub fn start(parts: &mut Parts, needs: &Needs<'_>) {
    modules_of_this_host(parts, needs);
    plugins(parts, needs);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_toggle_is_read_and_shown_as_in_netdata_conf() {
        let config = Arc::new(Config::new());
        let options = Conf(config.clone());
        for (default, shown) in [
            (Toggle::No, "no"),
            (Toggle::Yes, "yes"),
            (Toggle::Auto, "auto"),
        ] {
            assert_eq!(options.toggle("plugin:test", shown, default), default);
            assert_eq!(config.get("plugin:test", shown, "?"), shown);
        }
        config.set("plugin:test", "set", "on demand");
        let read = options.toggle("plugin:test", "set", Toggle::No);
        assert_eq!(read, Toggle::Auto);
    }
}
