// SPDX-License-Identifier: GPL-3.0-or-later
//! What the machine is, for all that want to know.

use std::sync::Arc;

use nd_process::Spawner;
use nd_system_info::{InstallType, SystemInfo};

use crate::environment::{self, Found};
use crate::scripts::Scripts;
use crate::settings::Settings;
use crate::status::StatusFile;
use crate::system;

/// The version of the metric correlations, which Cloud and parents get to know (`metric_correlations_version`).
const METRIC_CORRELATIONS: i32 = 1;

/// Finds what the machine is, and tells the status file. The variables of the children have it too: so the scripts are
/// ready only then.
pub async fn describe(
    settings: &Settings,
    found: Found<'_>,
    spawner: &Spawner,
    status: &StatusFile,
) -> (Scripts, Arc<SystemInfo>) {
    let (mut env, more) = environment::of_children(settings, found);
    let directory = env.directories.plugins.clone();
    let (mut info, applied) =
        system::startup_facts(spawner, &directory, &environment::variables(&env, &more)).await;
    env.system_info = applied;
    status.describe_hardware(&mut info);
    info.mc_version = METRIC_CORRELATIONS;
    let info = Arc::new(info);
    status.tell(|now| now.system_info = Some(info.clone()));
    let scripts = Scripts {
        spawner: spawner.clone(),
        directory,
        variables: environment::variables(&env, &more),
    };
    (scripts, info)
}

/// Parents and Cloud learn more than the status file: how the agent was installed, and of its machine learning.
pub fn for_others(info: &SystemInfo, settings: &Settings, is_trained: bool) -> Arc<SystemInfo> {
    let mut info = info.clone();
    info.set_install_type(&InstallType::read(&settings.directories.config));
    info.ml_capable = true;
    info.ml_enabled = is_trained;
    Arc::new(info)
}
