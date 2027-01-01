// SPDX-License-Identifier: GPL-3.0-or-later
//! Alerts: `nd-health` for `health.d`.
//!
//! - Needs: `[health]`, the metadata database for its log, dynamic configuration, the [`Scripts`] for the one that
//!   notifies, and the model, of which it hears through the hooks.
//! - Gives: `Arc<Health>` to the hooks, to the API, to the exporters and to the metadata.
//! - Runs: [`Health::run`] on a thread of its own. The scripts are child processes.
//! - Start: [`open`] before the first host, [`start`] after the hosts are loaded, so that no alert is evaluated for half a host.
//! - Stop: [`Step::ExportersHealthWeb`]. On a slow disk the log is written until [`Step::Metadata`], also what others did to
//!   the alerts meanwhile.
//! - Command: `reload-health`, also the signal USR2.
//! - [`cloud`](super::cloud) sends the alerts to Cloud.
//! - [`alerts`](super::alerts) are those of `alerts.d`.

mod page;

use std::path::Path;
use std::sync::Arc;
use std::time::Duration;

use nd_dyncfg::DynCfg;
use nd_health::{Health, Paths, SystemClock};
use nd_model::Hosts;
use nd_process::scripts::Processes;
use tokio::runtime::Handle;

use super::alerts;
use super::cloud::CloudHandles;
use super::metadata::Metadata;
use crate::boot::Agent;
use crate::commands::Command;
use crate::frame::Parts;
use crate::protocol::Answer;
use crate::scripts::Scripts;
use crate::settings::Settings;
use crate::shutdown::Step;

/// The log is cleaned each hour, for the first time when half of one is over.
const HALF_AN_HOUR: Duration = Duration::from_secs(1800);

pub fn open(
    settings: &Settings,
    scripts: &Scripts,
    metadata: &Metadata,
    hosts: &Arc<Hosts>,
    cloud: &CloudHandles,
    dyncfg: &Arc<DynCfg>,
) -> Arc<Health> {
    let dirs = &settings.directories;
    let plugins = dirs.plugins.first().map_or(Path::new(""), |first| first);
    let settings = nd_health::Settings::load(
        &settings.config,
        &Paths {
            user_config: &dirs.config,
            stock_config: &dirs.stock_config,
            plugins,
            lib: &dirs.lib,
        },
    );
    let environment = scripts.variables.to_vec();
    Health::new_cyclic(|me| nd_health::Parts {
        settings,
        hosts: hosts.clone(),
        clock: Arc::new(SystemClock::default()),
        database: metadata.database().clone(),
        scripts: Arc::new(Processes::new(
            scripts.spawner.clone(),
            Handle::current(),
            environment,
        )),
        page: Arc::new(page::AlertsPage::new(dyncfg.clone(), me.clone())),
        cloud: cloud.nodes.clone(),
    })
}

/// Reads the rules, and evaluates them from now on.
pub async fn start(parts: &mut Parts, agent: &Agent) {
    let health = &agent.health;
    let loading = health.clone();
    if tokio::task::spawn_blocking(move || loading.load())
        .await
        .is_err()
    {
        nd_log::fatal!("the start of health panicked");
    }
    let (reloaded, rules) = (health.clone(), agent.rules.clone());
    agent.commands.on(Command::ReloadHealth, move |_| {
        tracing::info!("COMMAND: Reloading HEALTH configuration.");
        reloaded.reload();
        // the log has the problems
        alerts::reload(&rules);
        Answer::silent()
    });

    // what others did to the alerts after the thread ended
    let last = health.clone();
    parts.on_stop_blocking(Step::Metadata, "last events of the alerts", move || {
        last.save_waiting();
    });
    let (running, stopped) = (health.clone(), health.clone());
    parts.thread_that_stores(
        Step::ExportersHealthWeb,
        Step::Metadata,
        "health",
        "HEALTH",
        move || stopped.stop(),
        move || running.run(),
    );
    let cleaned = health.clone();
    let mut is_due = false;
    parts.every_blocking(
        Step::Maintenance,
        "log of the alerts",
        HALF_AN_HOUR,
        move || {
            if is_due {
                cleaned.clean_logs();
            }
            is_due = !is_due;
        },
    );
}
