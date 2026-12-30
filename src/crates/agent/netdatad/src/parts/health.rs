// SPDX-License-Identifier: GPL-3.0-or-later
//! Alerts: `nd-health` for `health.d`.
//!
//! - Needs: `[health]`, the metadata database for its log, dynamic configuration, the [`Spawner`] and the variables of
//!   children for the notification script, and the model, of which it hears through the hooks.
//! - Gives: `Arc<Health>` to the hooks, to the API, to the exporters and to the metadata.
//! - Runs: [`Health::run`] on a thread of its own. The scripts are child processes.
//! - Start: [`open`] before the model, [`start`] after the hosts are loaded, so that no alert is evaluated for half a host.
//! - Stop: [`Step::ExportersHealthWeb`]. On a slow disk the log is written until [`Step::Metadata`], also what others did to
//!   the alerts meanwhile.
//! - Command: `reload-health`, also the signal USR2.
//! - [`cloud`](super::cloud) sends the alerts to Cloud.
//! - [`alerts`](super::alerts) are those of `alerts.d`.

mod page;

use std::path::Path;
use std::sync::Arc;
use std::time::Duration;

use nd_cloud_nodes::Nodes;
use nd_dyncfg::DynCfg;
use nd_health::{Health, Paths, Processes, SystemClock};
use nd_model::Hosts;
use nd_process::Spawner;
use nd_sqlite::Database;
use tokio::runtime::Handle;

use super::alerts::{self, Rules};
use crate::commands::{Command, Commands};
use crate::environment::Variables;
use crate::frame::Parts;
use crate::protocol::Answer;
use crate::settings::Settings;
use crate::shutdown::Step;

/// The log is cleaned each hour, for the first time when half of one is over.
const HALF_AN_HOUR: Duration = Duration::from_secs(1800);

pub struct Needs<'a> {
    pub settings: &'a Settings,
    pub database: Arc<Database>,
    pub dyncfg: &'a Arc<DynCfg>,
    pub spawner: &'a Spawner,
    pub variables: &'a Variables,
    pub cloud: Arc<Nodes>,
}

pub fn open(needs: &Needs<'_>) -> Arc<Health> {
    let dirs = &needs.settings.directories;
    let plugins = dirs.plugins.first().map_or(Path::new(""), |first| first);
    let settings = nd_health::Settings::load(
        &needs.settings.config,
        &Paths {
            user_config: &dirs.config,
            stock_config: &dirs.stock_config,
            plugins,
            lib: &dirs.lib,
        },
    );
    let page = Arc::new(page::Dashboard::new(needs.dyncfg.clone()));
    let environment = needs.variables.to_vec();
    let health = Health::new(nd_health::Parts {
        settings,
        clock: Arc::new(SystemClock::default()),
        database: needs.database.clone(),
        scripts: Arc::new(Processes::new(
            needs.spawner.clone(),
            Handle::current(),
            environment,
        )),
        page: page.clone(),
        cloud: needs.cloud.clone(),
    });
    page.connect(&health);
    health
}

/// Reads the rules, and evaluates them from now on.
pub async fn start(
    parts: &mut Parts,
    health: &Arc<Health>,
    hosts: &Arc<Hosts>,
    rules: &Arc<Rules>,
    commands: &Commands,
) {
    health.set_hosts(hosts);
    let loading = health.clone();
    if tokio::task::spawn_blocking(move || loading.load())
        .await
        .is_err()
    {
        nd_log::fatal!("the start of health panicked");
    }
    let (reloaded, rules) = (health.clone(), rules.clone());
    commands.on(Command::ReloadHealth, move |_| {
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
