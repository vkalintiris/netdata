// SPDX-License-Identifier: GPL-3.0-or-later
//! What the machine is, and whether it is going down.

use std::path::Path;
use std::sync::Arc;
use std::time::Duration;

use nd_process::{Command, Limits, Spawner, Stderr};
use nd_system_info::{InstallType, SCRIPT_OUTPUT_MAX, SCRIPT_TIMEOUT, SystemInfo};

use crate::environment::{self, Found, Variables};
use crate::scripts::Scripts;
use crate::settings::Settings;
use crate::status::StatusFile;

/// The version of the metric correlations, which Cloud and parents get to know (`metric_correlations_version`).
const METRIC_CORRELATIONS: i32 = 1;

/// A SIGTERM waits no longer than this before the shutdown begins.
const PATIENCE: Duration = Duration::from_secs(2);

/// Runs `system-info.sh`, which finds what the machine is. Without it the agent works, and knows less.
async fn ask(
    spawner: &Spawner,
    script: &Path,
    variables: &Variables,
) -> (SystemInfo, Vec<(String, String)>) {
    let mut info = SystemInfo::default();
    let mut command = Command::new(script);
    command
        .arg("--bounded")
        .envs(variables.iter().cloned())
        .stderr(Stderr::Log("system-info.sh".into()));
    let limits = Limits {
        timeout: SCRIPT_TIMEOUT,
        max_output: SCRIPT_OUTPUT_MAX,
    };
    let answer = match spawner.run(command, limits).await {
        Ok(output) => info.apply_startup(&output.stdout),
        Err(e) => {
            tracing::error!("SYSTEM INFO: cannot run '{}': {e:?}", script.display());
            Default::default()
        }
    };
    if answer.discarded > 0 {
        tracing::warn!(
            "SYSTEM INFO: {} of its lines were not understood",
            answer.discarded
        );
    }
    (info, answer.applied)
}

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
    let script = directory.join("system-info.sh");
    let (mut info, applied) = ask(spawner, &script, &environment::variables(&env, &more)).await;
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

/// Whether the machine is going down, which the status file tells apart from a stop of the daemon alone. C is told over
/// D-Bus by `logind`; systemd says the same to `systemctl`. `false` also where it cannot be known: no systemd, or nothing
/// that answers.
pub async fn is_stopping(spawner: &Spawner) -> bool {
    let mut command = Command::new("systemctl");
    command.arg("is-system-running").stderr(Stderr::Null);
    let limits = Limits {
        timeout: PATIENCE,
        max_output: 64,
    };
    // the exit code is a failure for every state but `running`
    let answer = spawner.run(command, limits).await;
    answer.is_ok_and(|output| output.stdout.trim_ascii() == b"stopping")
}
